//! One growing GPU instance buffer per custom shader pipeline.

use std::mem::size_of;

use bytemuck::Pod;

pub(crate) struct GpuInstances<T: Pod> {
    label: &'static str,
    buffer: Option<wgpu::Buffer>,
    capacity: usize,
    frame: Vec<T>,
}

impl<T: Pod> GpuInstances<T> {
    pub(crate) fn new(label: &'static str) -> Self {
        Self {
            label,
            buffer: None,
            capacity: 0,
            frame: Vec::new(),
        }
    }

    pub(crate) fn write_range(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        start: usize,
        data: &[T],
    ) {
        if data.is_empty() {
            return;
        }
        let end = start + data.len();
        if end > self.frame.len() {
            self.frame.resize(end, T::zeroed());
        }
        self.frame[start..end].copy_from_slice(data);

        if end > self.capacity {
            let capacity = end.next_power_of_two().max(4);
            let buffer = self.create(device, capacity);
            queue.write_buffer(&buffer, 0, bytemuck::cast_slice(&self.frame));
            self.buffer = Some(buffer);
            self.capacity = capacity;
            return;
        }

        let Some(buffer) = self.buffer.as_ref() else {
            return;
        };
        let offset = (start * size_of::<T>()) as wgpu::BufferAddress;
        queue.write_buffer(buffer, offset, bytemuck::cast_slice(data));
    }

    pub(crate) fn draw(
        &self,
        pass: &mut wgpu::RenderPass<'_>,
        pipeline: &wgpu::RenderPipeline,
        vertices: std::ops::Range<u32>,
        instances: std::ops::Range<u32>,
    ) {
        let Some(buffer) = self.buffer.as_ref() else {
            return;
        };
        pass.set_pipeline(pipeline);
        pass.set_vertex_buffer(0, buffer.slice(..));
        pass.draw(vertices, instances);
    }

    pub(crate) fn is_allocated(&self) -> bool {
        self.buffer.is_some()
    }

    pub(crate) fn trim(&mut self) {
        self.frame.clear();
    }

    fn create(&self, device: &wgpu::Device, capacity: usize) -> wgpu::Buffer {
        device.create_buffer(&wgpu::BufferDescriptor {
            label: Some(self.label),
            size: (capacity * size_of::<T>()) as wgpu::BufferAddress,
            usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        })
    }
}
