//! Seeded random input for tests.

/// A small xorshift generator, so a failure can be run again from its seed.
pub struct Random(pub u64);

impl Random {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    /// A number from 0 up to `limit`, or 0 if `limit` is 0.
    pub fn below(&mut self, limit: usize) -> usize {
        let value = usize::try_from(self.next() >> 32).unwrap();
        value.checked_rem(limit).unwrap_or(0)
    }

    /// Any byte, or one of the `pieces` that mean something to the parser.
    fn piece(&mut self, pieces: &[&[u8]]) -> Vec<u8> {
        if self.below(4) == 0 {
            vec![self.next().to_le_bytes()[0]]
        } else {
            pieces[self.below(pieces.len())].to_vec()
        }
    }

    /// In even rounds, pieces in any order. In odd rounds, `valid` with a few
    /// things added, removed or cut off.
    pub fn input(&mut self, pieces: &[&[u8]], valid: &[u8], round: u32) -> Vec<u8> {
        if round.is_multiple_of(2) {
            return (0..self.below(16))
                .flat_map(|_| self.piece(pieces))
                .collect();
        }
        let mut bytes = valid.to_vec();
        for _ in 0..self.below(4) {
            let at = self.below(bytes.len());
            match self.below(3) {
                0 => drop(bytes.splice(at..at, self.piece(pieces))),
                1 => bytes.truncate(at),
                _ if !bytes.is_empty() => drop(bytes.remove(at)),
                _ => {}
            }
        }
        bytes
    }
}
