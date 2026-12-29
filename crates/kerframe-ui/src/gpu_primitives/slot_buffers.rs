//! Shared GPU slot buffers for instanced primitives.

use bytemuck::Pod;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicU64, Ordering};

static NEXT_PRIMITIVE_ID: AtomicU64 = AtomicU64::new(1);

pub(crate) fn next_primitive_id() -> u64 {
    NEXT_PRIMITIVE_ID.fetch_add(1, Ordering::Relaxed)
}

/// Shared per-frame slots for a `Pipeline` type: each primitive instance owns a slot keyed by
/// its stable id so multiple prepares in one frame never overwrite each other's vertex data.
pub(crate) struct SlotBuffers {
    pub(crate) buffers: Vec<wgpu::Buffer>,
    capacities: Vec<usize>,
    pub(crate) current: BTreeMap<u64, (usize, u32, u64)>,
    previous: BTreeMap<u64, (usize, u32, u64)>,
    used_slots: BTreeSet<usize>,
}

impl SlotBuffers {
    pub(crate) fn new() -> Self {
        Self {
            buffers: Vec::new(),
            capacities: Vec::new(),
            current: BTreeMap::new(),
            previous: BTreeMap::new(),
            used_slots: BTreeSet::new(),
        }
    }

    pub(crate) fn write<T: Pod>(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        id: u64,
        revision: u64,
        data: &[T],
    ) {
        let visible_len = data.len().min(u32::MAX as usize);
        let count = visible_len as u32;
        if let Some(&(_, existing_count, existing_revision)) = self.current.get(&id)
            && existing_count == count
            && existing_revision == revision
        {
            return;
        }
        let previous = self.previous.get(&id).copied();
        let reusable_previous = previous.filter(|(slot, _, _)| !self.used_slots.contains(slot));
        let skip_write = reusable_previous.is_some_and(|(slot, old_count, old_revision)| {
            old_count == count
                && old_revision == revision
                && self
                    .capacities
                    .get(slot)
                    .is_some_and(|capacity| *capacity >= visible_len)
        });
        let slot = self
            .current
            .get(&id)
            .map(|value| value.0)
            .or_else(|| reusable_previous.map(|value| value.0))
            .or_else(|| (0..self.buffers.len()).find(|slot| !self.used_slots.contains(slot)))
            .unwrap_or(self.buffers.len());
        self.used_slots.insert(slot);
        if self.buffers.len() <= slot {
            let capacity = visible_len.max(1).next_power_of_two();
            self.buffers
                .push(create_vertex_buffer::<T>(device, capacity));
            self.capacities.push(capacity);
        } else if self.capacities[slot] < visible_len {
            let capacity = visible_len.next_power_of_two();
            self.buffers[slot] = create_vertex_buffer::<T>(device, capacity);
            self.capacities[slot] = capacity;
        }
        if visible_len > 0 && !skip_write {
            queue.write_buffer(
                &self.buffers[slot],
                0,
                bytemuck::cast_slice(&data[..visible_len]),
            );
        }
        self.current.insert(id, (slot, count, revision));
    }

    pub(crate) fn buffer_count(&self) -> usize {
        self.buffers.len()
    }

    pub(crate) fn allocation(&self, id: u64) -> Option<(&wgpu::Buffer, u32)> {
        let (slot, count, _) = *self.current.get(&id)?;
        self.buffers
            .get(slot)
            .map(|buffer| (buffer, count))
            .filter(|(_, count)| *count > 0)
    }

    pub(crate) fn trim(&mut self) {
        self.previous = std::mem::take(&mut self.current);
        self.used_slots.clear();
    }
}

pub(crate) fn create_vertex_buffer<T>(device: &wgpu::Device, capacity: usize) -> wgpu::Buffer {
    device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("kerframe-instanced-vertices"),
        size: (capacity * size_of::<T>()).max(1) as u64,
        usage: wgpu::BufferUsages::VERTEX
            | wgpu::BufferUsages::COPY_DST
            | if cfg!(test) {
                wgpu::BufferUsages::COPY_SRC
            } else {
                wgpu::BufferUsages::empty()
            },
        mapped_at_creation: false,
    })
}
