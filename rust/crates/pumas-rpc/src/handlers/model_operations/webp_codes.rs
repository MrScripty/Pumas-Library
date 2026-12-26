//! What the code tables of a lossless WebP take in memory.
//!
//! Such a file may bring five tables for each small part of its picture. The
//! decoder makes room for as many as the file says and has no limit for them,
//! so they are counted here before it runs. Only the bits before the pixels are
//! read, and nothing is kept of them but the largest number of a part.

use super::fresh_picture::{webp_blocks, Size};

/// A list that grows holds up to three times what is in it for a moment.
const GROWING: u64 = 3;

/// The decoder's own entry for the five tables of a part.
const PART: u64 = GROWING * 5 * 64;

/// The symbols of the five tables: lengths and green, red, blue, alpha, and
/// distances. The first has one more for each remembered colour.
const SYMBOLS: [usize; 5] = [256 + 24, 256, 256, 256, 40];

/// Set in the header of the extended form when the file is an animation.
const ANIMATED: u8 = 0x02;

/// The bytes for the tables of a WebP file with a picture of `size`; 0 for one
/// without lossless data. Counting ends above `most`. None for a file that the
/// decoder cannot read either, or that has frames and does not say so.
pub(super) fn memory(file: &[u8], size: Size, most: u64) -> Option<u64> {
    let blocks = || webp_blocks(file.get(12..).unwrap_or_default());
    let animated = match blocks().next()? {
        (b"VP8X", header) => header.first()? & ANIMATED != 0,
        _ => false,
    };
    let frame = blocks().find(|(name, _)| *name == b"ANMF");
    match (animated, frame) {
        // Only the first frame of an animation is read, and no still picture
        // beside it: its place and size, then its colours or their alpha.
        (true, Some((_, frame))) => {
            let side = |at: usize| {
                let bytes = frame.get(at..at + 3)?;
                Some(1 + u32::from_le_bytes([bytes[0], bytes[1], bytes[2], 0]))
            };
            let size = (side(6)?, side(9)?);
            let (name, block) = webp_blocks(frame.get(16..)?).next()?;
            of_block(name, block, size, most)
        }
        (false, None) => blocks()
            .map(|(name, block)| of_block(name, block, size, most))
            .sum(),
        _ => None,
    }
}

fn of_block(name: &[u8], block: &[u8], size: Size, most: u64) -> Option<u64> {
    let mut bits = Bits::new(block);
    match name {
        b"VP8L" => {
            // A mark, the size, whether alpha is used, and a version.
            let mark = bits.take(8)?;
            let own = (bits.take(14)? + 1, bits.take(14)? + 1);
            if mark != 0x2f || own != size {
                return None;
            }
            bits.take(4)?;
        }
        // Alpha beside a lossy picture: how it is written, then the same data.
        b"ALPH" => {
            if bits.take(8)? & 3 != 1 {
                return Some(0);
            }
        }
        _ => return Some(0),
    }
    picture(&mut bits, size, most)
}

/// The bits of a file, the lowest of each byte first.
struct Bits<'a> {
    rest: std::slice::Iter<'a, u8>,
    held: u64,
    count: u32,
}

impl<'a> Bits<'a> {
    fn new(block: &'a [u8]) -> Self {
        Self {
            rest: block.iter(),
            held: 0,
            count: 0,
        }
    }

    /// How many bits are still to be read.
    fn left(&self) -> usize {
        8 * self.rest.len() + self.count as usize
    }

    fn take(&mut self, count: u32) -> Option<u32> {
        while self.count < count {
            self.held |= u64::from(*self.rest.next()?) << self.count;
            self.count += 8;
        }
        let taken = self.held & ((1 << count) - 1);
        self.held >>= count;
        self.count -= count;
        Some(taken as u32)
    }
}

/// How the symbols of an alphabet are written.
struct Code {
    /// How many symbols are written with each number of bits.
    lengths: [usize; 16],
    /// The symbols, those with fewer bits first. A single one takes no bits.
    symbols: Vec<u16>,
}

impl Code {
    fn of(lengths_of: &[u8]) -> Option<Self> {
        let mut lengths = [0; 16];
        for length in lengths_of {
            lengths[usize::from(*length)] += 1;
        }
        lengths[0] = 0;
        let mut symbols = Vec::new();
        for length in 1..16 {
            let with = |(_, own): &(usize, &u8)| **own == length;
            let found = lengths_of.iter().enumerate().filter(with);
            if lengths[usize::from(length)] > 0 {
                symbols.extend(found.map(|(symbol, _)| symbol as u16));
            }
        }
        // Every row of bits means something, or the decoder refuses the file.
        let used: usize = (1..16).map(|length| lengths[length] << (15 - length)).sum();
        (symbols.len() == 1 || used == 1 << 15).then_some(Self { lengths, symbols })
    }

    fn read(bits: &mut Bits<'_>, alphabet: usize) -> Option<Self> {
        if bits.take(1)? == 1 {
            let two = bits.take(1)? == 1;
            let wide = bits.take(1)?;
            let mut symbols = vec![bits.take(1 + 7 * wide)? as u16];
            if two {
                symbols.push(bits.take(8)? as u16);
            }
            let known = symbols.iter().all(|symbol| usize::from(*symbol) < alphabet);
            let mut lengths = [0; 16];
            lengths[1] = symbols.len();
            return known.then_some(Self { lengths, symbols });
        }
        // The lengths are written with a code of their own.
        const ORDER: [usize; 19] = [
            17, 18, 0, 1, 2, 3, 4, 5, 16, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15,
        ];
        let mut own = [0; 19];
        let given = 4 + bits.take(4)? as usize;
        for place in &ORDER[..given] {
            own[*place] = bits.take(3)? as u8;
        }
        let own = Self::of(&own)?;
        let mut left = alphabet;
        if bits.take(1)? == 1 {
            let count = 2 + 2 * bits.take(3)?;
            left = 2 + bits.take(count)? as usize;
            if left > alphabet {
                return None;
            }
        }
        let mut lengths = Vec::with_capacity(alphabet);
        let mut before = 8;
        while lengths.len() < alphabet && left > 0 {
            left -= 1;
            let (length, times) = match own.next(bits)? {
                16 => (before, 3 + bits.take(2)?),
                17 => (0, 3 + bits.take(3)?),
                18 => (0, 11 + bits.take(7)?),
                length => {
                    if length != 0 {
                        before = length as u8;
                    }
                    (length as u8, 1)
                }
            };
            lengths.resize(lengths.len() + times as usize, length);
        }
        (lengths.len() <= alphabet).then_some(())?;
        Self::of(&lengths)
    }

    fn next(&self, bits: &mut Bits<'_>) -> Option<u16> {
        if let [only] = self.symbols[..] {
            return Some(only);
        }
        let (mut code, mut first, mut index) = (0, 0, 0);
        for count in &self.lengths[1..] {
            code |= bits.take(1)? as usize;
            if code < first + count {
                return self.symbols.get(index + code - first).copied();
            }
            index += count;
            first = (first + count) << 1;
            code <<= 1;
        }
        None
    }

    /// The bytes of the decoder's tables for it. The first has two for each
    /// row of up to ten bits. The second has up to 32 more for each row of
    /// which that is only the start, so fewer than six for each symbol.
    fn table(&self) -> u64 {
        if self.symbols.len() == 1 {
            return 0;
        }
        let longest = (1..16).rev().find(|length| self.lengths[*length] > 0);
        let first = 2_u64 << longest.unwrap_or(1).min(10);
        let further: usize = self.lengths[11..].iter().sum();
        first + GROWING * 2 * 6 * further as u64 + 32
    }
}

/// The five codes of a part.
fn codes(bits: &mut Bits<'_>, colors: usize) -> Option<[Code; 5]> {
    let mut read = |table: usize| {
        let more = if table == 0 { colors } else { 0 };
        Code::read(bits, SYMBOLS[table] + more)
    };
    Some([read(0)?, read(1)?, read(2)?, read(3)?, read(4)?])
}

/// How many colours are remembered.
fn colors(bits: &mut Bits<'_>) -> Option<usize> {
    if bits.take(1)? == 0 {
        return Some(0);
    }
    let count = bits.take(4)?;
    (1..=11).contains(&count).then_some(1 << count)
}

/// How many parts of `1 << bits` pixels a side has.
fn parts((width, height): Size, bits: u32) -> Size {
    (width.div_ceil(1 << bits), height.div_ceil(1 << bits))
}

/// The tables of a picture's data.
fn picture(bits: &mut Bits<'_>, mut size: Size, most: u64) -> Option<u64> {
    // What was done to the pixels to make them smaller, each at most once.
    let mut done = [false; 4];
    while bits.take(1)? == 1 {
        let kind = bits.take(2)?;
        if std::mem::replace(&mut done[kind as usize], true) {
            return None;
        }
        match kind {
            0 | 1 => {
                let side = bits.take(3)? + 2;
                small_picture(bits, parts(size, side))?;
            }
            2 => {}
            _ => {
                let colors = bits.take(8)? + 1;
                small_picture(bits, (colors, 1))?;
                // Few colours: several pixels are written as one.
                let together = match colors {
                    ..=2 => 3,
                    3..=4 => 2,
                    5..=16 => 1,
                    _ => 0,
                };
                size.0 = size.0.div_ceil(1 << together);
            }
        }
    }
    let colors = colors(bits)?;
    let mut count = 1;
    if bits.take(1)? == 1 {
        let side = bits.take(3)? + 2;
        count += u64::from(small_picture(bits, parts(size, side))?);
    }
    let mut memory = count * PART;
    for _ in 0..count {
        if memory > most {
            break;
        }
        let codes = codes(bits, colors)?;
        memory += codes.iter().map(Code::table).sum::<u64>();
    }
    Some(memory)
}

/// Pass over a picture that is written before the real one. Says the largest
/// number that its red and green give; in the last of them, that is the number
/// of a part.
fn small_picture(bits: &mut Bits<'_>, (width, height): Size) -> Option<u32> {
    let colors = colors(bits)?;
    let [green, red, blue, alpha, distance] = codes(bits, colors)?;
    let mut left = u64::from(width) * u64::from(height);
    let mut largest = 0;
    while left > 0 {
        let before = bits.left();
        match green.next(bits)? {
            low @ ..256 => {
                let high = red.next(bits)?;
                blue.next(bits)?;
                alpha.next(bits)?;
                largest = largest.max(u32::from(high) << 8 | u32::from(low));
                left -= 1;
            }
            // Earlier pixels once more: how many, and from where.
            length @ 256..280 => {
                left = left.checked_sub(u64::from(number(bits, length - 256)?))?;
                let from = distance.next(bits)?;
                number(bits, from)?;
            }
            // A remembered colour, which was there before.
            _ => left -= 1,
        }
        // Codes with one symbol take no bits, so all the rest is the same.
        if bits.left() == before {
            break;
        }
    }
    Some(largest)
}

/// A number that is written as a symbol and the bits after it.
fn number(bits: &mut Bits<'_>, symbol: u16) -> Option<u32> {
    let symbol = u32::from(symbol);
    if symbol < 4 {
        return Some(symbol + 1);
    }
    let count = (symbol - 2) >> 1;
    Some(((2 + (symbol & 1)) << count) + bits.take(count)? + 1)
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;

    /// Writes what [`Bits`] reads.
    #[derive(Default)]
    struct Writer(Vec<bool>);

    impl Writer {
        fn put(&mut self, value: u32, count: u32) -> &mut Self {
            self.0.extend((0..count).map(|bit| value >> bit & 1 == 1));
            self
        }

        /// A code with one symbol.
        fn only(&mut self, symbol: u32) -> &mut Self {
            self.put(0b101, 3).put(symbol, 8)
        }

        /// The same for a symbol from 256 to 338, which has a longer form.
        fn only_high(&mut self, symbol: u32) -> &mut Self {
            // The lengths 1 and 18, a run of zeros, have codes of one bit.
            self.put(0, 1).put(0, 4);
            for length in [0, 1, 0, 1] {
                self.put(length, 3);
            }
            // Four of them follow: 2 + 2, in 2 + 2 * 0 bits.
            self.put(1, 1).put(0, 3).put(2, 2);
            for zeros in [100, 100, symbol - 200] {
                self.put(1, 1).put(zeros - 11, 7);
            }
            self.put(0, 1)
        }

        /// A code whose first eleven symbols take 1, 2 and so on to 10 bits, and 10.
        fn long(&mut self) -> &mut Self {
            // The lengths 1 to 10 and 17 to 18 have codes of four bits, and the
            // four others that make it whole.
            self.put(0, 1).put(15, 4);
            let order = [
                17, 18, 0, 1, 2, 3, 4, 5, 16, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15,
            ];
            for place in order {
                self.put(if place < 16 { 4 } else { 0 }, 3);
            }
            // Eleven lengths follow: 2 + 9, in 2 + 2 * 1 bits.
            self.put(1, 1).put(1, 3).put(9, 4);
            for length in (1..=10).chain([10]) {
                // Such a code has its first bit first.
                let bits: u32 = length;
                self.put(bits.reverse_bits() >> 28, 4);
            }
            self
        }

        fn bytes(&self) -> Vec<u8> {
            let byte = |bits: &[bool]| {
                let bits = bits.iter().enumerate();
                bits.fold(0, |byte, (place, bit)| byte | u8::from(*bit) << place)
            };
            self.0.chunks(8).map(byte).collect()
        }
    }

    /// A grey WebP of `size` with `count` parts, each with five tables, but for
    /// the last, which is the one that is used.
    pub(in super::super) fn with_tables(size: Size, count: u32) -> Vec<u8> {
        let mut bits = Writer::default();
        bits.put(0x2f, 8)
            .put(size.0 - 1, 14)
            .put(size.1 - 1, 14)
            .put(0, 4);
        // Nothing done to the pixels, no colours remembered, parts of four
        // pixels, and the small picture that says which each is.
        bits.put(0, 1).put(0, 1).put(1, 1).put(0, 3).put(0, 1);
        let last = count - 1;
        bits.only(last & 255)
            .only(last >> 8)
            .only(0)
            .only(0)
            .only(0);
        for _ in 0..last {
            bits.long().long().long().long().long();
        }
        bits.only(128).only(128).only(128).only(255).only(0);
        let bits = bits.bytes();
        let mut file = b"WEBPVP8L".to_vec();
        file.extend_from_slice(&(bits.len() as u32).to_le_bytes());
        file.extend_from_slice(&bits);
        file.resize(file.len().next_multiple_of(2), 0);
        [&b"RIFF"[..], &(file.len() as u32).to_le_bytes(), &file].concat()
    }

    #[test]
    fn the_tables_of_each_part_are_counted() {
        for count in [1, 2, 300] {
            let file = with_tables((64, 48), count);
            let tables = memory(&file, (64, 48), u64::MAX).unwrap();
            let expected = u64::from(count) * PART + u64::from(count - 1) * 5 * (2048 + 32);
            assert_eq!(tables, expected);
            // The decoder finds the same picture behind them.
            let read = image::load_from_memory(&file).unwrap().into_rgb8();
            assert!(read.pixels().all(|pixel| pixel.0 == [128; 3]));
        }
        let file = with_tables((64, 48), 300);
        assert_eq!(memory(&file, (64, 47), u64::MAX), None);
        assert_eq!(memory(&file[..file.len() / 2], (64, 48), u64::MAX), None);
        // Counting ends early.
        let most = 1 << 20;
        let some = memory(&file, (64, 48), most).unwrap();
        assert!((most..2 * most).contains(&some), "{some}");
    }

    #[test]
    fn a_small_picture_that_takes_no_bits_is_passed_at_once() {
        // Too many pixels to pass one by one.
        let size = (u32::MAX, u32::MAX);
        // A colour, an earlier pixel once more, and both remembered colours.
        for (green, largest) in [(7, 0x0307), (256, 0), (280, 0), (281, 0)] {
            let mut bits = Writer::default();
            bits.put(1, 1).put(1, 4);
            if green < 256 {
                bits.only(green);
            } else {
                bits.only_high(green);
            }
            bits.only(3).only(0).only(0).only(0).put(0b1011, 4);
            let bytes = bits.bytes();
            let mut bits = Bits::new(&bytes);
            assert_eq!(small_picture(&mut bits, size), Some(largest), "{green}");
            // What comes after it is next.
            assert_eq!(bits.take(4), Some(0b1011), "{green}");
        }
    }
}
