//! Upload thread: owns the geometry allocator and the table of sections. Meshes go through a staging ring and the
//! copy queue; a finished batch reaches the render thread as a list of table entries plus the timeline value to look for.
//! The render thread never waits here, and this thread never waits for the render thread.
use crate::alloc::{Alloc, Allocator, Ring};
use crate::gpu::{Buffer, Ctx, Gpu, Res};
use crate::pack::{pack, Record, Write, NEW_OWNER};
use ash::vk;
use bytemuck::Zeroable;
use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering::Relaxed};
use std::sync::{mpsc, Arc};
use std::time::Duration;
use vc_core::{SectionMesh, SectionPos};

const CMDS: usize = 8;
const MAX_WRITES: usize = 1024;

pub enum Msg {
    Mesh(Box<SectionMesh>),
    Remove(SectionPos),
    Clear,
    /// The frame with this graphics timeline value was the first to use the batch.
    Used { frame: u64, retire: Vec<Alloc>, slots: Vec<u32> },
    Quit,
}
pub struct Batch { pub ready_at: u64, pub writes: Vec<Write>, pub retire: Vec<Alloc>, pub slots: Vec<u32>, pub high: u32 }

#[derive(Default)]
pub struct Shared { pub waiting: AtomicUsize, pub geometry_used: AtomicU64, pub uploaded: AtomicU64, pub full: AtomicBool }

/// Hands meshes to the renderer. Clone it freely; no call ever blocks.
#[derive(Clone)]
pub struct Uploader { pub(crate) tx: mpsc::Sender<Msg>, pub(crate) shared: Arc<Shared> }
impl Uploader {
    /// Shows this mesh, replacing the older one at the same place. A mesh older than the one shown is dropped.
    pub fn upload(&self, m: SectionMesh) {
        self.shared.waiting.fetch_add(1, Relaxed);
        if self.tx.send(Msg::Mesh(Box::new(m))).is_err() { self.shared.waiting.fetch_sub(1, Relaxed); }
    }
    pub fn remove(&self, p: SectionPos) { let _ = self.tx.send(Msg::Remove(p)); }
    pub fn clear(&self) { let _ = self.tx.send(Msg::Clear); }
    /// Meshes handed in but not yet copied: mesh pools can slow down when this grows.
    pub fn waiting(&self) -> usize { self.shared.waiting.load(Relaxed) }
    /// The geometry buffer was full at the last upload; those meshes wait for space.
    pub fn is_full(&self) -> bool { self.shared.full.load(Relaxed) }
}

struct Entry { slot: Option<u32>, alloc: Option<Alloc>, version: u64 }

pub struct Worker {
    pub gpu: Arc<Gpu>,
    pub geometry: vk::Buffer,
    pub staging: Buffer,
    pub timeline: vk::Semaphore,
    pub frames: vk::Semaphore,
    pub tx: mpsc::Sender<Batch>,
    pub shared: Arc<Shared>,
    pool: vk::CommandPool,
    cmds: Vec<vk::CommandBuffer>,
    ring: Ring,
    alloc: Allocator,
    map: HashMap<SectionPos, Entry>,
    free_slots: Vec<u32>,
    high: u32,
    max_slots: u32,
    submitted: u64,
    inflight: VecDeque<(u64, u64)>,
    copies: Vec<vk::BufferCopy>,
    staged: u64,
    batch: Batch,
    retired: VecDeque<(u64, Vec<Alloc>)>,
    stalled: VecDeque<Box<SectionMesh>>,
    data: Vec<[u32; 4]>,
    cut: Vec<[u32; 4]>,
}

fn empty_batch() -> Batch { Batch { ready_at: 0, writes: vec![], retire: vec![], slots: vec![], high: 0 } }

impl Worker {
    #[allow(clippy::too_many_arguments)]
    pub fn new(gpu: Arc<Gpu>, geometry: vk::Buffer, units: u32, staging: Buffer, timeline: vk::Semaphore, frames: vk::Semaphore, tx: mpsc::Sender<Batch>, shared: Arc<Shared>, max_slots: u32) -> Res<Worker> {
        unsafe {
            let pool = gpu.dev.create_command_pool(&vk::CommandPoolCreateInfo::default().queue_family_index(gpu.transfer.family).flags(vk::CommandPoolCreateFlags::RESET_COMMAND_BUFFER), None).ctx("pool")?;
            let cmds = gpu.dev.allocate_command_buffers(&vk::CommandBufferAllocateInfo::default().command_pool(pool).command_buffer_count(CMDS as u32)).ctx("command buffers")?;
            let ring = Ring::new(staging.size);
            Ok(Worker { gpu, geometry, staging, timeline, frames, tx, shared, pool, cmds, ring, alloc: Allocator::new(units), map: HashMap::new(), free_slots: vec![], high: 0, max_slots,
                submitted: 0, inflight: VecDeque::new(), copies: vec![], staged: 0, batch: empty_batch(), retired: VecDeque::new(), stalled: VecDeque::new(), data: vec![], cut: vec![] })
        }
    }

    pub fn run(mut self, rx: mpsc::Receiver<Msg>) {
        if let Err(e) = self.work(&rx) { eprintln!("upload thread stopped: {e}"); }
        let _ = self.gpu.wait(self.timeline, self.submitted);
        unsafe {
            self.gpu.dev.destroy_command_pool(self.pool, None);
            self.gpu.drop_buffer(&self.staging);
        }
    }

    fn work(&mut self, rx: &mpsc::Receiver<Msg>) -> Res<()> {
        loop {
            // Old geometry waits for a frame to end: look again soon. Otherwise sleep until there is work.
            let mut next = if self.retired.is_empty() && self.stalled.is_empty() { rx.recv().ok() } else {
                match rx.recv_timeout(Duration::from_millis(2)) { Ok(m) => Some(m), Err(mpsc::RecvTimeoutError::Timeout) => { self.reclaim()?; continue; } Err(_) => None }
            };
            if next.is_none() { return Ok(()); }
            while let Some(m) = next {
                match m {
                    Msg::Mesh(m) => { self.mesh(m)?; self.shared.waiting.fetch_sub(1, Relaxed); }
                    Msg::Remove(p) => self.remove(p)?,
                    Msg::Clear => {
                        self.stalled.clear();
                        for p in self.map.keys().copied().collect::<Vec<_>>() { self.remove(p)?; }
                    }
                    Msg::Used { frame, retire, slots } => {
                        self.free_slots.extend(slots);
                        self.retired.push_back((frame, retire));
                    }
                    Msg::Quit => return Ok(()),
                }
                if self.batch.writes.len() >= MAX_WRITES || self.staged >= self.ring.cap / 4 { self.flush()?; }
                next = rx.try_recv().ok();
            }
            self.flush()?;
            self.reclaim()?;
        }
    }

    fn reclaim(&mut self) -> Res<()> {
        let done = self.gpu.reached(self.frames);
        while self.retired.front().is_some_and(|r| r.0 <= done) {
            for a in self.retired.pop_front().unwrap().1 { self.alloc.free(a); }
        }
        // Meshes that found no room: go once round the queue (a failed try costs one bitmap lookup).
        for _ in 0..self.stalled.len() {
            let m = self.stalled.pop_front().unwrap();
            self.mesh(m)?;
            if self.batch.writes.len() >= MAX_WRITES { self.flush()?; }
        }
        self.shared.full.store(!self.stalled.is_empty(), Relaxed);
        self.shared.geometry_used.store(self.alloc.used * 16, Relaxed);
        self.flush()
    }

    fn write(&mut self, slot: u32, rec: Record) { self.batch.writes.push(Write { slot, pad: [0; 3], rec }); }

    fn remove(&mut self, p: SectionPos) -> Res<()> {
        self.stalled.retain(|m| m.pos != p);
        if let Some(e) = self.map.remove(&p) { self.hide(e.slot, e.alloc); }
        if self.batch.writes.len() >= MAX_WRITES { self.flush()?; }
        Ok(())
    }
    fn hide(&mut self, slot: Option<u32>, alloc: Option<Alloc>) {
        self.batch.retire.extend(alloc);
        if let Some(s) = slot { self.write(s, Record::zeroed()); self.batch.slots.push(s); }
    }

    fn mesh(&mut self, m: Box<SectionMesh>) -> Res<()> {
        if self.map.get(&m.pos).is_some_and(|e| e.version > m.version) { return Ok(()); }
        let units = m.mesh.cubes.len() + m.mesh.models.len() + m.mesh.translucent.len();
        if !self.alloc.fits(units as u32) { self.stalled.push_back(m); return Ok(()); }
        let (mut data, mut cut) = (std::mem::take(&mut self.data), std::mem::take(&mut self.cut));
        let mut rec = pack(m.pos, &m.mesh, &mut data, &mut cut);
        let r = self.place(m, &data, &mut rec);
        (self.data, self.cut) = (data, cut);
        r
    }
    fn place(&mut self, m: Box<SectionMesh>, data: &[[u32; 4]], rec: &mut Record) -> Res<()> {
        let pos = m.pos;
        if data.is_empty() {
            let old = self.map.insert(pos, Entry { slot: None, alloc: None, version: m.version });
            if let Some(e) = old { self.hide(e.slot, e.alloc); }
            return Ok(());
        }
        let slot = self.map.get(&pos).and_then(|e| e.slot);
        if slot.is_none() && self.free_slots.is_empty() && self.high == self.max_slots { self.stalled.push_back(m); return Ok(()); }
        let Some(a) = self.alloc.alloc(data.len() as u32) else { self.stalled.push_back(m); return Ok(()); };
        let slot = slot.unwrap_or_else(|| {
            rec.flags |= NEW_OWNER;
            self.free_slots.pop().unwrap_or_else(|| { self.high += 1; self.high - 1 })
        });
        rec.base = a.offset;
        let piece = (self.ring.cap / 4) as usize / 16;
        for (i, part) in data.chunks(piece).enumerate() {
            let at = self.stage(size_of_val(part) as u64)?;
            unsafe { self.staging.write(at, part) };
            self.copies.push(vk::BufferCopy { src_offset: at, dst_offset: (a.offset as usize + i * piece) as u64 * 16, size: size_of_val(part) as u64 });
            self.staged += size_of_val(part) as u64;
        }
        self.write(slot, *rec);
        if let Some(e) = self.map.insert(pos, Entry { slot: Some(slot), alloc: Some(a), version: m.version }) { self.batch.retire.extend(e.alloc); }
        self.shared.uploaded.fetch_add(1, Relaxed);
        Ok(())
    }

    fn stage(&mut self, size: u64) -> Res<u64> {
        loop {
            if let Some(at) = self.ring.take(size) { return Ok(at); }
            self.flush_copies()?;
            let (value, head) = self.inflight.pop_front().ok_or("staging ring too small")?;
            self.gpu.wait(self.timeline, value)?;
            self.ring.tail = head;
        }
    }

    fn flush_copies(&mut self) -> Res<()> {
        if self.copies.is_empty() { return Ok(()); }
        let value = self.submitted + 1;
        if value > CMDS as u64 { self.gpu.wait(self.timeline, value - CMDS as u64)?; }
        let cmd = self.cmds[value as usize % CMDS];
        let d = &self.gpu.dev;
        unsafe {
            d.begin_command_buffer(cmd, &vk::CommandBufferBeginInfo::default().flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT)).ctx("begin")?;
            d.cmd_copy_buffer(cmd, self.staging.raw, self.geometry, &self.copies);
            d.end_command_buffer(cmd).ctx("end")?;
            // The signal makes the copies available; the render queue's wait on the same value makes them visible.
            let sig = [vk::SemaphoreSubmitInfo::default().semaphore(self.timeline).value(value).stage_mask(vk::PipelineStageFlags2::ALL_TRANSFER)];
            let c = [vk::CommandBufferSubmitInfo::default().command_buffer(cmd)];
            let q = self.gpu.transfer.raw.lock().unwrap();
            d.queue_submit2(*q, &[vk::SubmitInfo2::default().command_buffer_infos(&c).signal_semaphore_infos(&sig)], vk::Fence::null()).ctx("copy submit")?;
        }
        self.submitted = value;
        self.inflight.push_back((value, self.ring.head));
        self.copies.clear();
        self.staged = 0;
        let done = self.gpu.reached(self.timeline);
        while self.inflight.front().is_some_and(|i| i.0 <= done) { self.ring.tail = self.inflight.pop_front().unwrap().1; }
        Ok(())
    }

    fn flush(&mut self) -> Res<()> {
        self.flush_copies()?;
        if self.batch.writes.is_empty() && self.batch.retire.is_empty() { return Ok(()); }
        let mut b = std::mem::replace(&mut self.batch, empty_batch());
        b.ready_at = self.submitted;
        b.high = self.high;
        let _ = self.tx.send(b);
        Ok(())
    }
}
