//! Mesh worker threads. Nearest and in-view sections first, urgent ones before all others.
use crate::{mesh, FluidLayers, Rules, Scratch};
use glam::{DVec3, Vec3};
use std::cmp::Reverse;
use std::collections::{BinaryHeap, VecDeque};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use vc_core::*;
use vc_world::{empty_snapshot, FastMap, FastSet, Neighborhood};

/// Something a worker can turn into a snapshot.
pub trait Source: Send + 'static {
    fn pos(&self) -> SectionPos;
    fn version(&self) -> u64;
    /// Either returns a snapshot it already holds or fills `buf`.
    fn snapshot<'a>(&'a self, buf: &'a mut Snapshot) -> &'a Snapshot;
}
impl Source for Neighborhood {
    fn pos(&self) -> SectionPos {
        self.pos
    }
    fn version(&self) -> u64 {
        self.version
    }
    fn snapshot<'a>(&'a self, buf: &'a mut Snapshot) -> &'a Snapshot {
        self.fill(buf);
        buf
    }
}
impl Source for Snapshot {
    fn pos(&self) -> SectionPos {
        self.pos
    }
    fn version(&self) -> u64 {
        self.version
    }
    fn snapshot<'a>(&'a self, _: &'a mut Snapshot) -> &'a Snapshot {
        self
    }
}

#[derive(Clone)]
pub struct PoolConfig {
    /// 0 = cores - 3.
    pub threads: usize,
    /// Finished meshes not yet collected; workers pause when this many are waiting.
    pub max_ready: usize,
    pub fluids: FluidLayers,
    pub rules: Rules,
}
impl Default for PoolConfig {
    fn default() -> Self {
        PoolConfig { threads: 0, max_ready: 256, fluids: FluidLayers::default(), rules: Rules::default() }
    }
}

#[derive(PartialEq, Eq, PartialOrd, Ord, Clone, Copy)]
struct Entry {
    /// smaller first: urgent bit, then weighted distance
    key: u64,
    version: u64,
    pos: SectionPos,
}

struct Camera {
    pos: DVec3,
    forward: Vec3,
}
impl Camera {
    fn key(&self, p: SectionPos, urgent: bool) -> u64 {
        let centre = DVec3::new(p.x as f64, p.y as f64, p.z as f64) * 16.0 + DVec3::splat(8.0);
        let to = (centre - self.pos).as_vec3();
        let dist = to.length();
        // in view: within about 60 degrees of the view direction, widened by the section's radius
        let seen = dist < 32.0 || self.forward.dot(to) > 0.5 * dist - 14.0;
        let score = dist * if seen { 1.0 } else { 3.0 };
        (!urgent as u64) << 40 | (score * 16.0) as u64
    }
}

struct State<J> {
    jobs: FastMap<SectionPos, (J, bool)>,
    queue: BinaryHeap<Reverse<Entry>>,
    ready: VecDeque<SectionMesh>,
    /// Positions in `ready`, so that replacing one there needs no search otherwise.
    waiting: FastSet<SectionPos>,
    /// Threads asleep on `work` / `done`; nobody is woken when there is none.
    idle: usize,
    consumers: usize,
    /// Newest (submitted, delivered) version of every section seen and not removed.
    versions: FastMap<SectionPos, (u64, u64)>,
    busy: usize,
    camera: Camera,
    /// Camera the queue was last ordered for.
    ordered: (SectionPos, Vec3),
    quit: bool,
}
struct Shared<J> {
    state: Mutex<State<J>>,
    work: Condvar,
    done: Condvar,
    max_ready: usize,
}

impl<J> Shared<J> {
    fn pop(&self, st: &mut State<J>) -> Option<SectionMesh> {
        let m = st.ready.pop_front()?;
        st.waiting.remove(&m.pos);
        // a worker may be holding back for this slot
        if st.idle > 0 && !st.queue.is_empty() {
            self.work.notify_one();
        }
        Some(m)
    }
}

pub struct MeshPool<J: Source = Neighborhood> {
    shared: Arc<Shared<J>>,
    threads: Vec<JoinHandle<()>>,
}

impl<J: Source> MeshPool<J> {
    pub fn new(table: Arc<BlockTable>, config: PoolConfig) -> Self {
        let n = match config.threads {
            0 => std::thread::available_parallelism().map_or(4, |n| n.get()).saturating_sub(3).max(1),
            n => n,
        };
        let shared = Arc::new(Shared {
            state: Mutex::new(State {
                jobs: FastMap::default(),
                queue: BinaryHeap::new(),
                ready: VecDeque::new(),
                waiting: FastSet::default(),
                idle: 0,
                consumers: 0,
                versions: FastMap::default(),
                busy: 0,
                camera: Camera { pos: DVec3::ZERO, forward: Vec3::Z },
                ordered: (SectionPos { x: 0, y: 0, z: 0 }, Vec3::Z),
                quit: false,
            }),
            work: Condvar::new(),
            done: Condvar::new(),
            max_ready: config.max_ready.max(1),
        });
        let threads = (0..n)
            .map(|i| {
                let (shared, table) = (shared.clone(), table.clone());
                let (fluids, rules) = (config.fluids, config.rules.clone());
                std::thread::Builder::new()
                    .name(format!("mesh-{i}"))
                    .spawn(move || worker(&shared, &table, fluids, rules))
                    .expect("spawn mesh worker")
            })
            .collect();
        MeshPool { shared, threads }
    }
    pub fn threads(&self) -> usize {
        self.threads.len()
    }

    /// Queues a section, replacing an older queued version of it. `urgent` jumps the queue; a
    /// change to an already shown section next to the camera does so by itself.
    pub fn submit(&self, job: J, urgent: bool) {
        let (pos, version) = (job.pos(), job.version());
        let mut st = self.shared.state.lock().unwrap();
        let st = &mut *st;
        let seen = st.versions.entry(pos).or_insert((0, 0));
        if version < seen.0 {
            return;
        }
        let near = (st.camera.pos / 16.0).floor() - DVec3::new(pos.x as f64, pos.y as f64, pos.z as f64);
        let edit = seen.1 != 0 && version > seen.1 && near.abs().max_element() <= 1.0;
        seen.0 = version;
        let urgent = urgent || edit || st.jobs.get(&pos).is_some_and(|j| j.1);
        st.jobs.insert(pos, (job, urgent));
        st.queue.push(Reverse(Entry { key: st.camera.key(pos, urgent), version, pos }));
        if st.queue.len() > 4 * st.jobs.len() + 64 {
            reorder(st);
        }
        if st.idle > 0 {
            self.shared.work.notify_one();
        }
    }
    /// Forgets a section (unloaded): no mesh of it will be delivered afterwards.
    pub fn remove(&self, pos: SectionPos) {
        let mut st = self.shared.state.lock().unwrap();
        st.jobs.remove(&pos);
        st.versions.remove(&pos);
        if st.waiting.remove(&pos) {
            st.ready.retain(|m| m.pos != pos);
        }
        self.shared.work.notify_all();
    }
    pub fn remove_chunk(&self, c: ChunkPos) {
        let mut st = self.shared.state.lock().unwrap();
        let st = &mut *st;
        let here = |p: &SectionPos| p.x == c.x && p.z == c.z;
        st.jobs.retain(|p, _| !here(p));
        st.versions.retain(|p, _| !here(p));
        st.ready.retain(|m| !here(&m.pos));
        st.waiting.retain(|p| !here(p));
        self.shared.work.notify_all();
    }
    /// Re-orders the queue when the camera has moved to another section or turned noticeably.
    pub fn set_camera(&self, pos: DVec3, forward: Vec3) {
        let mut st = self.shared.state.lock().unwrap();
        st.camera = Camera { pos, forward: forward.normalize_or_zero() };
        let at = SectionPos { x: (pos.x / 16.0).floor() as i32, y: (pos.y / 16.0).floor() as i32, z: (pos.z / 16.0).floor() as i32 };
        if at != st.ordered.0 || st.camera.forward.dot(st.ordered.1) < 0.96 {
            st.ordered = (at, st.camera.forward);
            reorder(&mut st);
        }
    }
    pub fn try_recv(&self) -> Option<SectionMesh> {
        self.shared.pop(&mut self.shared.state.lock().unwrap())
    }
    /// Waits for a mesh; for the upload thread.
    pub fn recv_timeout(&self, timeout: Duration) -> Option<SectionMesh> {
        let end = Instant::now() + timeout;
        let mut st = self.shared.state.lock().unwrap();
        loop {
            if let Some(m) = self.shared.pop(&mut st) {
                return Some(m);
            }
            let left = end.checked_duration_since(Instant::now())?;
            st.consumers += 1;
            st = self.shared.done.wait_timeout(st, left).unwrap().0;
            st.consumers -= 1;
        }
    }
    /// (queued, being meshed, waiting to be collected)
    pub fn load(&self) -> (usize, usize, usize) {
        let st = self.shared.state.lock().unwrap();
        (st.jobs.len(), st.busy, st.ready.len())
    }
}

impl<J: Source> Drop for MeshPool<J> {
    fn drop(&mut self) {
        self.shared.state.lock().unwrap().quit = true;
        self.shared.work.notify_all();
        for t in self.threads.drain(..) {
            let _ = t.join();
        }
    }
}

fn reorder<J: Source>(st: &mut State<J>) {
    let camera = &st.camera;
    let mut v = std::mem::take(&mut st.queue).into_vec();
    v.clear();
    v.extend(st.jobs.iter().map(|(&pos, (job, urgent))| Reverse(Entry { key: camera.key(pos, *urgent), version: job.version(), pos })));
    st.queue = v.into();
}

fn sleep<'a, J>(shared: &Shared<J>, mut st: MutexGuard<'a, State<J>>) -> MutexGuard<'a, State<J>> {
    st.idle += 1;
    let mut st = shared.work.wait(st).unwrap();
    st.idle -= 1;
    st
}

fn worker<J: Source>(shared: &Shared<J>, table: &BlockTable, fluids: FluidLayers, rules: Rules) {
    let mut scratch = Scratch::new();
    scratch.set_fluid_layers(fluids);
    scratch.set_rules(rules);
    let mut buf = empty_snapshot();
    let mut st = shared.state.lock().unwrap();
    loop {
        if st.quit {
            return;
        }
        let Some(&Reverse(top)) = st.queue.peek() else {
            st = sleep(shared, st);
            continue;
        };
        let Some(&(_, urgent)) = st.jobs.get(&top.pos).filter(|j| j.0.version() == top.version) else {
            st.queue.pop(); // replaced or removed
            continue;
        };
        if !urgent && st.ready.len() + st.busy >= shared.max_ready {
            st = sleep(shared, st);
            continue;
        }
        st.queue.pop();
        let (job, _) = st.jobs.remove(&top.pos).unwrap();
        st.busy += 1;
        if st.idle > 0 && !st.queue.is_empty() {
            shared.work.notify_one();
        }
        drop(st);

        let out = mesh(job.snapshot(&mut buf), table, &mut scratch);
        drop(job);

        st = shared.state.lock().unwrap();
        let s = &mut *st;
        s.busy -= 1;
        let Some(seen) = s.versions.get_mut(&top.pos) else { continue };
        if seen.1 >= top.version {
            continue; // a newer mesh got there first
        }
        seen.1 = top.version;
        let done = SectionMesh { pos: top.pos, version: top.version, mesh: out };
        if !s.waiting.insert(done.pos) {
            if let Some(old) = s.ready.iter_mut().find(|m| m.pos == done.pos) {
                *old = done;
            }
        } else if urgent {
            s.ready.push_front(done);
        } else {
            s.ready.push_back(done);
        }
        if s.consumers > 0 {
            shared.done.notify_one();
        }
    }
}
