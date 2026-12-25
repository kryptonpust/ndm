//! A set of piece indices with a fixed size.

/// Which pieces a device holds. Bit `i` is `bytes[i / 8] & (1 << (i % 8))`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Bitfield {
    bytes: Vec<u8>,
    len: u32,
}

impl Bitfield {
    /// An empty set over `len` pieces.
    pub fn new(len: u32) -> Self {
        Self {
            bytes: vec![0; len.div_ceil(8) as usize],
            len,
        }
    }

    /// All of `len` pieces.
    pub fn full(len: u32) -> Self {
        let mut b = Self {
            bytes: vec![0xff; len.div_ceil(8) as usize],
            len,
        };
        b.trim();
        b
    }

    /// From its wire form. `None` if it has the wrong size or names pieces past the end.
    pub fn from_bytes(bytes: Vec<u8>, len: u32) -> Option<Self> {
        if bytes.len() != len.div_ceil(8) as usize {
            return None;
        }
        let given = Self { bytes, len };
        let mut trimmed = given.clone();
        trimmed.trim();
        (trimmed == given).then_some(given)
    }

    fn trim(&mut self) {
        if !self.len.is_multiple_of(8)
            && let Some(last) = self.bytes.last_mut()
        {
            *last &= (1 << (self.len % 8)) - 1;
        }
    }

    /// The wire form.
    pub fn as_bytes(&self) -> &[u8] {
        &self.bytes
    }

    /// Number of pieces this set is about.
    pub fn len(&self) -> u32 {
        self.len
    }

    /// Whether no piece is in the set.
    pub fn is_empty(&self) -> bool {
        self.bytes.iter().all(|&b| b == 0)
    }

    /// Whether every piece is in the set.
    pub fn is_full(&self) -> bool {
        self.count() == self.len
    }

    /// Number of pieces in the set.
    pub fn count(&self) -> u32 {
        self.bytes.iter().map(|b| b.count_ones()).sum()
    }

    /// Whether piece `i` is in the set.
    pub fn get(&self, i: u32) -> bool {
        i < self.len && self.bytes[(i / 8) as usize] & (1 << (i % 8)) != 0
    }

    /// Add piece `i`; false if it was there already or does not exist.
    pub fn set(&mut self, i: u32) -> bool {
        if i >= self.len || self.get(i) {
            return false;
        }
        self.bytes[(i / 8) as usize] |= 1 << (i % 8);
        true
    }

    /// Remove piece `i`.
    pub fn clear(&mut self, i: u32) {
        if i < self.len {
            self.bytes[(i / 8) as usize] &= !(1 << (i % 8));
        }
    }

    /// Add everything in `other`.
    pub fn union(&mut self, other: &Self) {
        for (a, b) in self.bytes.iter_mut().zip(&other.bytes) {
            *a |= b;
        }
    }

    /// Remove everything in `other`.
    pub fn subtract(&mut self, other: &Self) {
        for (a, b) in self.bytes.iter_mut().zip(&other.bytes) {
            *a &= !b;
        }
    }

    /// Keep only what is also in `other`.
    pub fn intersect(&mut self, other: &Self) {
        for (a, b) in self.bytes.iter_mut().zip(&other.bytes) {
            *a &= b;
        }
    }

    /// The pieces in the set, ascending.
    pub fn iter(&self) -> impl Iterator<Item = u32> + '_ {
        (0u32..)
            .zip(&self.bytes)
            .filter(|&(_, &b)| b != 0)
            .flat_map(|(i, &b)| {
                (0..8)
                    .filter(move |j| b & (1 << j) != 0)
                    .map(move |j| i * 8 + j)
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn set_operations() {
        let mut a = Bitfield::new(11);
        assert!(a.is_empty() && a.set(0) && a.set(10));
        assert!(!a.set(10) && !a.set(11));
        assert_eq!(a.iter().collect::<Vec<_>>(), [0, 10]);
        let mut b = Bitfield::full(11);
        assert!(b.is_full());
        b.subtract(&a);
        assert_eq!(b.count(), 9);
        b.union(&a);
        assert!(b.is_full());
        b.intersect(&a);
        assert_eq!(b, a);
        a.clear(0);
        assert!(!a.get(0) && !a.get(99));
    }

    #[test]
    fn wire_form_is_strict() {
        assert!(Bitfield::from_bytes(vec![0xff, 0x07], 11).is_some());
        assert!(Bitfield::from_bytes(vec![0xff, 0x0f], 11).is_none());
        assert!(Bitfield::from_bytes(vec![0xff], 11).is_none());
        assert!(Bitfield::from_bytes(vec![0xff, 0, 0], 11).is_none());
    }
}
