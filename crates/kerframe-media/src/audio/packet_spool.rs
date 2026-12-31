//! Bounded video packet deferral while the parallel PCM pass is still running.
//! When RAM crosses the configured limit, write a private sequential temp file.
//! The record format is process-local and preserves codec side data verbatim.

#![expect(
    unsafe_code,
    reason = "FFmpeg packet payload and side data buffers are isolated in kerframe-media"
)]

use std::collections::VecDeque;
use std::fs::File;
use std::io::{BufReader, BufWriter, Read, Seek, Write};
use std::path::PathBuf;

use rsmpeg::avcodec::AVPacket;
use rsmpeg::avutil::AVRational;
use rsmpeg::ffi;

use crate::MediaError;

pub(crate) const DEFAULT_PACKET_MEMORY: usize = 96 * 1024 * 1024;
const MAX_PAYLOAD: usize = 512 * 1024 * 1024;
const MAX_SIDE_ITEMS: usize = 64;
const OVERHEAD: usize = 160;

pub(crate) struct PacketSpool {
    store: WriteStore,
    budget: usize,
    spool_dir: PathBuf,
}

enum WriteStore {
    Memory {
        packets: VecDeque<AVPacket>,
        bytes: usize,
    },
    Disk {
        file: BufWriter<File>,
        records: usize,
    },
}

pub(crate) struct PacketReader {
    store: ReadStore,
    pending: Option<AVPacket>,
}

enum ReadStore {
    Memory(VecDeque<AVPacket>),
    Disk {
        file: BufReader<File>,
        records: usize,
    },
}

impl PacketSpool {
    pub(crate) fn new(budget: usize, spool_dir: PathBuf) -> Self {
        Self {
            store: WriteStore::Memory {
                packets: VecDeque::new(),
                bytes: 0,
            },
            budget,
            spool_dir,
        }
    }

    pub(crate) fn push(&mut self, packet: AVPacket) -> Result<(), MediaError> {
        let volume = packet_bytes(&packet)?;
        if let WriteStore::Memory { packets, bytes } = &mut self.store {
            let footprint = bytes.saturating_add(volume);
            if footprint <= self.budget {
                packets.push_back(packet);
                *bytes = footprint;
                return Ok(());
            }
            let mut file = BufWriter::new(tempfile::tempfile_in(&self.spool_dir)?);
            let records = packets.len();
            while let Some(previous) = packets.pop_front() {
                write_packet(&mut file, &previous)?;
            }
            self.store = WriteStore::Disk { file, records };
        }
        let WriteStore::Disk { file, records } = &mut self.store else {
            return Err(MediaError::InvalidData(
                "unable to open deferred video storage".to_owned(),
            ));
        };
        write_packet(file, &packet)?;
        *records = records.checked_add(1).ok_or_else(overflow)?;
        Ok(())
    }

    pub(crate) fn into_reader(self) -> Result<PacketReader, MediaError> {
        let store = match self.store {
            WriteStore::Memory { packets, .. } => ReadStore::Memory(packets),
            WriteStore::Disk { file, records } => {
                let mut file = file
                    .into_inner()
                    .map_err(std::io::IntoInnerError::into_error)?;
                file.rewind()?;
                ReadStore::Disk {
                    file: BufReader::new(file),
                    records,
                }
            }
        };
        Ok(PacketReader {
            store,
            pending: None,
        })
    }
}

impl PacketReader {
    pub(crate) fn drain_to(
        &mut self,
        max_us: i64,
        base: AVRational,
        mut emit: impl FnMut(AVPacket) -> Result<(), MediaError>,
    ) -> Result<bool, MediaError> {
        loop {
            let packet = match self.pending.take() {
                Some(packet) => Some(packet),
                None => self.next()?,
            };
            let Some(packet) = packet else {
                return Ok(true);
            };
            let timestamp = if packet.dts == ffi::AV_NOPTS_VALUE {
                packet.pts
            } else {
                packet.dts
            };
            if max_us != i64::MAX
                && timestamp != ffi::AV_NOPTS_VALUE
                && i128::from(timestamp) * i128::from(base.num) * 1_000_000
                    > i128::from(max_us) * i128::from(base.den)
            {
                self.pending = Some(packet);
                return Ok(false);
            }
            emit(packet)?;
        }
    }

    fn next(&mut self) -> Result<Option<AVPacket>, MediaError> {
        match &mut self.store {
            ReadStore::Memory(packets) => Ok(packets.pop_front()),
            ReadStore::Disk { file, records } => {
                if *records == 0 {
                    return Ok(None);
                }
                let packet = read_packet(file)?;
                *records -= 1;
                Ok(Some(packet))
            }
        }
    }
}

fn overflow() -> MediaError {
    MediaError::InvalidData("encoded packet spool size exceeds safe limits".to_owned())
}

fn packet_bytes(packet: &AVPacket) -> Result<usize, MediaError> {
    let count = usize::try_from(packet.size).map_err(|_| overflow())?;
    if count > MAX_PAYLOAD {
        return Err(overflow());
    }
    let mut budget = count.checked_add(OVERHEAD).ok_or_else(overflow)?;
    for side in sides(packet)? {
        budget = budget
            .checked_add(side.size)
            .and_then(|v| v.checked_add(16))
            .ok_or_else(overflow)?;
        if budget > MAX_PAYLOAD {
            return Err(overflow());
        }
    }
    Ok(budget)
}

fn sides(packet: &AVPacket) -> Result<&[ffi::AVPacketSideData], MediaError> {
    let len = usize::try_from(packet.side_data_elems).map_err(|_| overflow())?;
    if len == 0 {
        return Ok(&[]);
    }
    if packet.side_data.is_null() || len > MAX_SIDE_ITEMS {
        return Err(overflow());
    }
    // SAFETY: packet owns side_data_elems immutable entries for this borrow.
    Ok(unsafe { std::slice::from_raw_parts(packet.side_data, len) })
}

fn payload(ptr: *const u8, len: usize) -> Result<(), MediaError> {
    if len > MAX_PAYLOAD || (len != 0 && ptr.is_null()) {
        return Err(overflow());
    }
    Ok(())
}

fn write_packet(file: &mut impl Write, packet: &AVPacket) -> Result<(), MediaError> {
    let size = usize::try_from(packet.size).map_err(|_| overflow())?;
    let side = sides(packet)?;
    payload(packet.data, size)?;
    file.write_all(&(size as u32).to_le_bytes())?;
    file.write_all(&(side.len() as u32).to_le_bytes())?;
    for time in [packet.pts, packet.dts, packet.duration, packet.pos] {
        file.write_all(&time.to_le_bytes())?;
    }
    for field in [
        packet.flags,
        packet.stream_index,
        packet.time_base.num,
        packet.time_base.den,
    ] {
        file.write_all(&field.to_le_bytes())?;
    }
    if size != 0 {
        // SAFETY: packet owns size readable data bytes while borrowed.
        file.write_all(unsafe { std::slice::from_raw_parts(packet.data, size) })?;
    }
    for entry in side {
        payload(entry.data, entry.size)?;
        let kind = i32::try_from(entry.type_ as i64).map_err(|_| overflow())?;
        file.write_all(&kind.to_le_bytes())?;
        file.write_all(&(entry.size as u32).to_le_bytes())?;
        if entry.size != 0 {
            // SAFETY: the referenced FFmpeg side data has entry.size bytes.
            file.write_all(unsafe { std::slice::from_raw_parts(entry.data, entry.size) })?;
        }
    }
    Ok(())
}

fn read_exact<const N: usize>(file: &mut impl Read) -> Result<[u8; N], MediaError> {
    let mut bytes = [0; N];
    file.read_exact(&mut bytes)?;
    Ok(bytes)
}

fn read_packet(file: &mut impl Read) -> Result<AVPacket, MediaError> {
    let bytes = u32::from_le_bytes(read_exact(file)?) as usize;
    let sides = u32::from_le_bytes(read_exact(file)?) as usize;
    if bytes > MAX_PAYLOAD || sides > MAX_SIDE_ITEMS {
        return Err(overflow());
    }
    let mut packet = AVPacket::new();
    if bytes != 0 {
        // SAFETY: this is a fresh AVPacket; the signed size has a checked upper bound.
        let ret = unsafe { ffi::av_new_packet(packet.as_mut_ptr(), bytes as i32) };
        if ret < 0 {
            return Err(overflow());
        }
    }
    packet.set_pts(i64::from_le_bytes(read_exact(file)?));
    packet.set_dts(i64::from_le_bytes(read_exact(file)?));
    packet.set_duration(i64::from_le_bytes(read_exact(file)?));
    packet.set_pos(i64::from_le_bytes(read_exact(file)?));
    packet.set_flags(i32::from_le_bytes(read_exact(file)?));
    packet.set_stream_index(i32::from_le_bytes(read_exact(file)?));
    let num = i32::from_le_bytes(read_exact(file)?);
    let den = i32::from_le_bytes(read_exact(file)?);
    // SAFETY: packet is an owned, initialized AVPacket.
    unsafe {
        (*packet.as_mut_ptr()).time_base = AVRational { num, den };
    }
    if bytes != 0 {
        payload(packet.data, bytes)?;
        // SAFETY: successful av_new_packet allocated a unique writable array of bytes bytes.
        file.read_exact(unsafe { std::slice::from_raw_parts_mut(packet.data, bytes) })?;
    }
    let mut total = bytes;
    for _ in 0..sides {
        let raw_kind = i32::from_le_bytes(read_exact(file)?);
        let len = u32::from_le_bytes(read_exact(file)?) as usize;
        total = total
            .checked_add(len)
            .filter(|&n| n <= MAX_PAYLOAD)
            .ok_or_else(overflow)?;
        if raw_kind < 0 || i64::from(raw_kind) >= i64::from(ffi::AV_PKT_DATA_NB) {
            return Err(overflow());
        }
        #[cfg_attr(
            all(windows, target_env = "msvc"),
            expect(
                trivial_numeric_casts,
                reason = "bindgen maps AVPacketSideDataType to i32 with the MSVC target"
            )
        )]
        let kind = raw_kind as ffi::AVPacketSideDataType;
        // SAFETY: packet is writable, kind is a known FFmpeg side data type and len is bounded.
        let buffer = unsafe { ffi::av_packet_new_side_data(packet.as_mut_ptr(), kind, len) };
        if buffer.is_null() {
            return Err(overflow());
        }
        if len != 0 {
            // SAFETY: FFmpeg returned a non-null writable side data block of len bytes.
            file.read_exact(unsafe { std::slice::from_raw_parts_mut(buffer, len) })?;
        }
    }
    Ok(packet)
}

#[cfg(test)]
mod tests {
    use super::{PacketSpool, ReadStore, sides};
    use crate::MediaError;
    use rsmpeg::avcodec::AVPacket;
    use rsmpeg::avutil::AVRational;
    use rsmpeg::ffi;

    #[test]
    fn spill_keeps_order_timestamps_and_side_data() -> Result<(), MediaError> {
        let mut spool = PacketSpool::new(1, std::env::temp_dir());
        for i in [3_i64, 15, 20] {
            let mut packet = AVPacket::new();
            packet.set_pts(i);
            packet.set_dts(i - 2);
            packet.set_duration(5);
            // SAFETY: packet is exclusively owned and ffmpeg writes one byte.
            let ptr = unsafe {
                ffi::av_packet_new_side_data(packet.as_mut_ptr(), ffi::AV_PKT_DATA_SKIP_SAMPLES, 1)
            };
            assert!(!ptr.is_null());
            // SAFETY: the pointer was just allocated for one writable byte.
            unsafe {
                *ptr = i as u8;
            }
            spool.push(packet)?;
        }
        let mut reader = spool.into_reader()?;
        assert!(matches!(reader.store, ReadStore::Disk { .. }));
        let mut seen = Vec::new();
        let base = AVRational { num: 1, den: 1000 };
        assert!(!reader.drain_to(5_000, base, |packet| {
            assert_eq!(packet.pts, 3);
            seen.push(packet.dts);
            assert_eq!(packet.duration, 5);
            assert_eq!(sides(&packet)?[0].size, 1);
            // SAFETY: side data length was checked above.
            assert_eq!(unsafe { *sides(&packet)?[0].data }, 3);
            Ok(())
        })?);
        assert!(reader.drain_to(i64::MAX, base, |packet| {
            seen.push(packet.dts);
            Ok(())
        })?);
        assert_eq!(seen, [1, 13, 18]);
        Ok(())
    }
}
