//! Top-level ISO BMFF boxes in encoded test outputs.

pub(crate) fn top_level_boxes(
    bytes: &[u8],
) -> Result<Vec<(&[u8], usize, usize)>, Box<dyn std::error::Error>> {
    let mut boxes = Vec::new();
    let mut offset = 0_usize;
    while offset < bytes.len() {
        let Some(header) = bytes.get(offset..offset + 8) else {
            return Err(format!("truncated box header at offset {offset}").into());
        };
        let size32 = u32::from_be_bytes([header[0], header[1], header[2], header[3]]);
        let kind = &bytes[offset + 4..offset + 8];
        let (header_len, size) = match size32 {
            0 => (8_usize, bytes.len() - offset),
            1 => {
                let Some(extended) = bytes.get(offset + 8..offset + 16) else {
                    return Err(format!("truncated 64-bit box header at offset {offset}").into());
                };
                let mut raw = [0_u8; 8];
                raw.copy_from_slice(extended);
                let size = usize::try_from(u64::from_be_bytes(raw))
                    .map_err(|_| format!("box too large at offset {offset}"))?;
                (16_usize, size)
            }
            value => (
                8_usize,
                usize::try_from(value)
                    .map_err(|_| format!("invalid box size at offset {offset}"))?,
            ),
        };
        if size < header_len {
            return Err(format!("invalid box size {size} at offset {offset}").into());
        }
        let Some(end) = offset.checked_add(size) else {
            return Err(format!("box end overflows at offset {offset}").into());
        };
        if end > bytes.len() {
            return Err(format!("box at offset {offset} extends past EOF").into());
        }
        boxes.push((kind, offset, size));
        offset = end;
    }
    Ok(boxes)
}
