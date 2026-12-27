//! Sub-allocator for the one big geometry buffer, and the staging ring. Pure logic, no Vulkan.
//! Two-level free lists (power of two, then 8 steps) give O(1) alloc and free; neighbours merge on free.

const NONE: u32 = u32::MAX;
const BINS: usize = 32 * 8;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Alloc { pub offset: u32, pub size: u32, node: u32 }

#[derive(Clone, Copy)]
struct Node { offset: u32, size: u32, used: bool, left: u32, right: u32, prev: u32, next: u32 }

pub struct Allocator {
    nodes: Vec<Node>,
    spare: Vec<u32>,
    heads: [u32; BINS],
    top: u32,
    low: [u8; 32],
    pub used: u64,
}

/// Bin whose sizes are all <= size (where a free block is filed).
fn bin_floor(size: u32) -> usize {
    if size < 8 { return size as usize; }
    let e = 31 - size.leading_zeros();
    (((e - 2) << 3) | ((size >> (e - 3)) & 7)) as usize
}
/// First bin where every block is >= size (where a search starts).
fn bin_ceil(size: u32) -> usize {
    if size < 8 { return size as usize; }
    let e = 31 - size.leading_zeros();
    let b = bin_floor(size);
    if size & ((1 << (e - 3)) - 1) != 0 { b + 1 } else { b }
}

impl Allocator {
    pub fn new(capacity: u32) -> Self {
        let mut a = Allocator { nodes: Vec::new(), spare: Vec::new(), heads: [NONE; BINS], top: 0, low: [0; 32], used: 0 };
        let n = a.node(Node { offset: 0, size: capacity, used: false, left: NONE, right: NONE, prev: NONE, next: NONE });
        a.link(n);
        a
    }
    fn node(&mut self, n: Node) -> u32 {
        if let Some(i) = self.spare.pop() { self.nodes[i as usize] = n; i } else { self.nodes.push(n); self.nodes.len() as u32 - 1 }
    }
    fn link(&mut self, i: u32) {
        let b = bin_floor(self.nodes[i as usize].size);
        let head = self.heads[b];
        let n = &mut self.nodes[i as usize];
        n.used = false;
        n.prev = NONE;
        n.next = head;
        if head != NONE { self.nodes[head as usize].prev = i; }
        self.heads[b] = i;
        self.low[b >> 3] |= 1 << (b & 7);
        self.top |= 1 << (b >> 3);
    }
    fn unlink(&mut self, i: u32) {
        let n = self.nodes[i as usize];
        if n.next != NONE { self.nodes[n.next as usize].prev = n.prev; }
        if n.prev != NONE { self.nodes[n.prev as usize].next = n.next; return; }
        let b = bin_floor(n.size);
        self.heads[b] = n.next;
        if n.next == NONE {
            self.low[b >> 3] &= !(1 << (b & 7));
            if self.low[b >> 3] == 0 { self.top &= !(1 << (b >> 3)); }
        }
    }
    fn find(&self, from: usize) -> Option<usize> {
        let t = from >> 3;
        if t >= 32 { return None; }
        let low = self.low[t] & (0xffu32 << (from & 7)) as u8;
        if low != 0 { return Some(t << 3 | low.trailing_zeros() as usize); }
        let top = if t == 31 { 0 } else { self.top & (u32::MAX << (t + 1)) };
        if top == 0 { return None; }
        let t = top.trailing_zeros() as usize;
        Some(t << 3 | self.low[t].trailing_zeros() as usize)
    }
    pub fn fits(&self, size: u32) -> bool { size == 0 || self.find(bin_ceil(size)).is_some() }
    pub fn alloc(&mut self, size: u32) -> Option<Alloc> {
        if size == 0 { return None; }
        let b = self.find(bin_ceil(size))?;
        let i = self.heads[b];
        self.unlink(i);
        let n = self.nodes[i as usize];
        debug_assert!(n.size >= size && !n.used);
        if n.size > size {
            let rest = self.node(Node { offset: n.offset + size, size: n.size - size, used: false, left: i, right: n.right, prev: NONE, next: NONE });
            if n.right != NONE { self.nodes[n.right as usize].left = rest; }
            self.nodes[i as usize].right = rest;
            self.nodes[i as usize].size = size;
            self.link(rest);
        }
        self.nodes[i as usize].used = true;
        self.used += size as u64;
        Some(Alloc { offset: n.offset, size, node: i })
    }
    pub fn free(&mut self, a: Alloc) {
        let i = a.node;
        let n = self.nodes[i as usize];
        assert!(n.used && n.offset == a.offset && n.size == a.size, "geometry block freed twice");
        self.used -= a.size as u64;
        let mut n = n;
        if n.left != NONE && !self.nodes[n.left as usize].used {
            let l = n.left;
            self.unlink(l);
            let ln = self.nodes[l as usize];
            n.offset = ln.offset;
            n.size += ln.size;
            n.left = ln.left;
            self.spare.push(l);
        }
        if n.right != NONE && !self.nodes[n.right as usize].used {
            let r = n.right;
            self.unlink(r);
            let rn = self.nodes[r as usize];
            n.size += rn.size;
            n.right = rn.right;
            self.spare.push(r);
        }
        if n.left != NONE { self.nodes[n.left as usize].right = i; }
        if n.right != NONE { self.nodes[n.right as usize].left = i; }
        self.nodes[i as usize] = n;
        self.link(i);
    }
}

/// Positions only ever grow; the byte offset is position % capacity.
pub struct Ring { pub cap: u64, pub head: u64, pub tail: u64 }
impl Ring {
    pub fn new(cap: u64) -> Self { Ring { cap, head: 0, tail: 0 } }
    /// A piece that does not wrap around, or None until `tail` has moved on.
    pub fn take(&mut self, size: u64) -> Option<u64> {
        debug_assert!(size <= self.cap);
        let at = self.head % self.cap;
        let start = if at + size > self.cap { self.head + self.cap - at } else { self.head };
        if self.tail == self.head { self.tail = start; } // empty: the skipped end is free too
        if start + size - self.tail > self.cap { return None; }
        self.head = start + size;
        Some(start % self.cap)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn rng(s: &mut u64) -> u32 { *s ^= *s << 13; *s ^= *s >> 7; *s ^= *s << 17; (*s >> 20) as u32 }

    #[test]
    fn bins_bracket_sizes() {
        for s in (1..100_000u32).chain([1 << 20, (1 << 28) + 1, u32::MAX >> 1]) {
            assert!(bin_floor(s) <= bin_ceil(s) && bin_ceil(s) <= bin_floor(s) + 1);
            assert!(bin_floor(s) <= bin_floor(s + 1));
        }
    }
    #[test]
    fn random_use_never_overlaps_and_merges_back() {
        let cap = 1 << 20;
        let mut a = Allocator::new(cap);
        let mut owner = vec![0u32; cap as usize];
        let mut live: Vec<(Alloc, u32)> = vec![];
        let mut s = 0x1234_5678_9abc_def1u64;
        let mut full = 0;
        for id in 1..60_000u32 {
            if rng(&mut s) % 100 < 55 || live.is_empty() {
                let size = 1 + rng(&mut s) % if rng(&mut s) % 10 == 0 { 20_000 } else { 900 };
                match a.alloc(size) {
                    Some(x) => {
                        assert_eq!(x.size, size);
                        for c in &mut owner[x.offset as usize..(x.offset + size) as usize] { assert_eq!(*c, 0); *c = id; }
                        live.push((x, id));
                    }
                    None => full += 1,
                }
            } else {
                let k = rng(&mut s) as usize % live.len();
                let (x, id) = live.swap_remove(k);
                for c in &mut owner[x.offset as usize..(x.offset + x.size) as usize] { assert_eq!(*c, id); *c = 0; }
                a.free(x);
            }
            assert_eq!(a.used, live.iter().map(|l| l.0.size as u64).sum::<u64>());
        }
        assert!(full > 0, "the test must also reach a full buffer");
        for (x, _) in live { a.free(x); }
        assert_eq!(a.alloc(cap).map(|x| x.offset), Some(0));
    }
    #[test]
    #[should_panic]
    fn double_free_is_caught() { let mut a = Allocator::new(100); let x = a.alloc(10).unwrap(); a.free(x); a.free(x); }
    #[test]
    fn ring_waits_for_the_tail() {
        let mut r = Ring::new(100);
        assert_eq!(r.take(60), Some(0));
        assert_eq!(r.take(30), Some(60));
        assert_eq!(r.take(20), None);
        r.tail = 60;
        assert_eq!(r.take(20), Some(0)); // skipped the last 10 bytes
        assert_eq!(r.take(50), None);
        r.tail = r.head;
        assert_eq!(r.take(100), Some(0));
    }
}
