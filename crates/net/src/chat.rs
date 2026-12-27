//! Unsigned chat. No key or chat session exists here and nothing is ever signed. The server still tracks
//! which signed messages of others we have seen, so that bookkeeping is kept as the vanilla client does it.

const WINDOW: usize = 20;

/// Java's `Arrays.hashCode(byte[])`.
fn java_hash(bytes: &[u8]) -> i32 { bytes.iter().fold(1i32, |h, &b| h.wrapping_mul(31).wrapping_add(b as i8 as i32)) }

/// Only a hash of each signature is kept: all the acknowledgement needs.
#[derive(Default)]
pub struct LastSeen { seen: [Option<i32>; WINDOW], tail: usize, offset: i32 }

impl LastSeen {
    /// A signed message arrived. Returns the count for `chat_ack` when the server needs telling.
    pub fn add(&mut self, signature: &[u8]) -> Option<i32> {
        self.seen[self.tail] = Some(java_hash(signature));
        self.tail = (self.tail + 1) % WINDOW;
        self.offset += 1;
        (self.offset > 64).then(|| std::mem::take(&mut self.offset))
    }
    /// (message count, acknowledged bit set, checksum) for the next chat message.
    pub fn update(&mut self) -> (i32, [u8; 3], u8) {
        let mut bits = [0u8; 3];
        let mut sum = 1i32;
        for i in 0..WINDOW {
            if let Some(h) = self.seen[(self.tail + i) % WINDOW] {
                bits[i / 8] |= 1 << (i % 8);
                sum = sum.wrapping_mul(31).wrapping_add(h);
            }
        }
        (std::mem::take(&mut self.offset), bits, (sum as u8).max(1))
    }
}

/// For the small mark in the chat screen.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChatStatus { Unsigned, ServerRequiresSigning }

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn last_seen_window() {
        let mut l = LastSeen::default();
        assert_eq!(l.update(), (0, [0; 3], 1));
        assert_eq!(l.add(&[1; 256]), None);
        let (n, bits, sum) = l.update();
        // newest is the highest of the 20 bits
        assert_eq!((n, bits), (1, [0, 0, 0b1000]));
        assert_eq!(sum, (31i32.wrapping_add(java_hash(&[1; 256])) as u8).max(1));
        let acks: Vec<i32> = (0..130).filter_map(|i| l.add(&[i as u8; 256])).collect();
        assert_eq!(acks, [65, 65]);
        assert_eq!(l.update().1, [0xff, 0xff, 0x0f]);
    }
}
