//! Tells the video decoder that pictures arrive in the order they are shown.
//!
//! Without that promise, or with room for a single picture, GStreamer's
//! hardware decoders hold each one until the next arrives: a whole frame of
//! delay. The Xbox never reorders pictures, so the header is completed here.

const NAL_SPS: u8 = 7;
/// Aspect ratio code followed by an explicit ratio.
const EXTENDED_SAR: u32 = 255;
const MAX_REFERENCES: u32 = 16;

/// What a stream said about its pictures before being completed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Promise {
    pub profile: u32,
    pub references: u32,
    /// `(reordered, buffered)` pictures, if it said anything.
    pub restriction: Option<(u32, u32)>,
}

/// Completes the headers in `stream`, a whole picture with start codes.
/// Nothing is returned when there is nothing to change.
pub fn promise_ordered_pictures(stream: &[u8]) -> Option<(Vec<u8>, Promise)> {
    let mut out = Vec::new();
    let mut copied = 0;
    let mut found = None;
    let mut starts = start_codes(stream).peekable();
    while let Some(start) = starts.next() {
        let unit = stream.get(start..)?;
        match unit.first()? & 0x1f {
            NAL_SPS => {}
            // Slices: the headers always come first.
            1..=5 => break,
            _ => continue,
        }
        let end = starts.peek().map_or(stream.len(), |next| next - 3);
        // The zeroes before a start code are not part of the header.
        let trimmed = stream[start..end]
            .iter()
            .rposition(|byte| *byte != 0)
            .map_or(start, |last| start + last + 1);
        if let Some((header, promise)) = rewrite_sps(&stream[start..trimmed]) {
            out.extend_from_slice(&stream[copied..start]);
            out.extend_from_slice(&header);
            copied = trimmed;
            found = Some(promise);
        }
    }
    out.extend_from_slice(&stream[copied..]);
    found.map(|promise| (out, promise))
}

/// Where each unit begins, right after its start code.
fn start_codes(stream: &[u8]) -> impl Iterator<Item = usize> + '_ {
    stream
        .windows(3)
        .enumerate()
        .filter(|(_, code)| *code == [0, 0, 1])
        .map(|(index, _)| index + 3)
}

fn rewrite_sps(unit: &[u8]) -> Option<(Vec<u8>, Promise)> {
    let payload = without_escapes(unit.get(1..)?);
    let mut bits = Copier::new(&payload);
    let profile = bits.fixed(8)?;
    bits.fixed(16)?;
    bits.golomb()?;
    if matches!(
        profile,
        44 | 83 | 86 | 100 | 110 | 118 | 122 | 128 | 134 | 135 | 138 | 139 | 244
    ) {
        let chroma = bits.golomb()?;
        if chroma == 3 {
            bits.fixed(1)?;
        }
        bits.golomb()?;
        bits.golomb()?;
        bits.fixed(1)?;
        if bits.flag()? {
            for index in 0..if chroma == 3 { 12 } else { 8 } {
                if bits.flag()? {
                    bits.scaling_list(if index < 6 { 16 } else { 64 })?;
                }
            }
        }
    }
    bits.golomb()?;
    match bits.golomb()? {
        0 => {
            bits.golomb()?;
        }
        1 => {
            bits.fixed(1)?;
            bits.golomb()?;
            bits.golomb()?;
            for _ in 0..bits.golomb()?.min(255) {
                bits.golomb()?;
            }
        }
        _ => {}
    }
    let references = bits.golomb()?;
    bits.fixed(1)?;
    bits.golomb()?;
    bits.golomb()?;
    if !bits.flag()? {
        bits.fixed(1)?;
    }
    bits.fixed(1)?;
    if bits.flag()? {
        for _ in 0..4 {
            bits.golomb()?;
        }
    }

    let mut restriction = None;
    if bits.read(1)? == 1 {
        bits.write(1, 1);
        bits.usability()?;
        if bits.read(1)? == 1 {
            bits.write(1, 1);
            bits.fixed(1)?;
            for _ in 0..4 {
                bits.golomb()?;
            }
            restriction = Some((bits.read_golomb()?, bits.read_golomb()?));
        } else {
            bits.unrestricted();
        }
    } else {
        // Every optional part of the description, absent.
        bits.write(1, 1);
        bits.write(0, 8);
        bits.unrestricted();
    }
    bits.write_golomb(0);
    // One more than the references, or a full buffer delays the picture.
    bits.write_golomb((references + 1).min(MAX_REFERENCES));

    let mut header = vec![unit[0]];
    header.extend(with_escapes(&bits.finish()));
    let promise = Promise {
        profile,
        references,
        restriction,
    };
    Some((header, promise))
}

fn without_escapes(unit: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(unit.len());
    let mut zeroes = 0;
    for &byte in unit {
        if zeroes >= 2 && byte == 3 {
            zeroes = 0;
            continue;
        }
        zeroes = if byte == 0 { zeroes + 1 } else { 0 };
        out.push(byte);
    }
    out
}

fn with_escapes(payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(payload.len() + 4);
    let mut zeroes = 0;
    for &byte in payload {
        if zeroes >= 2 && byte <= 3 {
            out.push(3);
            zeroes = 0;
        }
        zeroes = if byte == 0 { zeroes + 1 } else { 0 };
        out.push(byte);
    }
    out
}

/// Reads a header while writing the same fields to a new one.
struct Copier<'a> {
    data: &'a [u8],
    position: usize,
    out: Vec<u8>,
    written: usize,
}

impl<'a> Copier<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self {
            data,
            position: 0,
            out: Vec::with_capacity(data.len() + 8),
            written: 0,
        }
    }

    fn read(&mut self, count: u32) -> Option<u32> {
        let mut value = 0;
        for _ in 0..count {
            let byte = *self.data.get(self.position / 8)?;
            value = value << 1 | u32::from(byte >> (7 - self.position % 8) & 1);
            self.position += 1;
        }
        Some(value)
    }

    fn write(&mut self, value: u32, count: u32) {
        for shift in (0..count).rev() {
            if self.written.is_multiple_of(8) {
                self.out.push(0);
            }
            if value >> shift & 1 == 1 {
                self.out[self.written / 8] |= 1 << (7 - self.written % 8);
            }
            self.written += 1;
        }
    }

    fn read_golomb(&mut self) -> Option<u32> {
        let mut zeroes = 0;
        while self.read(1)? == 0 {
            zeroes += 1;
            if zeroes > 31 {
                return None;
            }
        }
        Some((1u32 << zeroes) - 1 + self.read(zeroes)?)
    }

    fn write_golomb(&mut self, value: u32) {
        let value = u64::from(value) + 1;
        let length = value.ilog2();
        self.write(0, length);
        self.write(1, 1);
        self.write((value - (1 << length)) as u32, length);
    }

    fn fixed(&mut self, count: u32) -> Option<u32> {
        let value = self.read(count)?;
        self.write(value, count);
        Some(value)
    }

    fn flag(&mut self) -> Option<bool> {
        Some(self.fixed(1)? == 1)
    }

    fn golomb(&mut self) -> Option<u32> {
        let value = self.read_golomb()?;
        self.write_golomb(value);
        Some(value)
    }

    fn scaling_list(&mut self, size: usize) -> Option<()> {
        let mut next = 8i64;
        for _ in 0..size {
            let code = i64::from(self.golomb()?);
            let delta = if code % 2 == 1 {
                (code + 1) / 2
            } else {
                -(code / 2)
            };
            next = (next + delta).rem_euclid(256);
            if next == 0 {
                break;
            }
        }
        Some(())
    }

    /// Everything in the usability information before the restrictions.
    fn usability(&mut self) -> Option<()> {
        if self.flag()? && self.fixed(8)? == EXTENDED_SAR {
            self.fixed(32)?;
        }
        if self.flag()? {
            self.fixed(1)?;
        }
        if self.flag()? {
            self.fixed(4)?;
            if self.flag()? {
                self.fixed(24)?;
            }
        }
        if self.flag()? {
            self.golomb()?;
            self.golomb()?;
        }
        if self.flag()? {
            self.fixed(32)?;
            self.fixed(32)?;
            self.fixed(1)?;
        }
        let mut timed = false;
        for _ in 0..2 {
            if self.flag()? {
                timed = true;
                let schedules = self.golomb()?.min(31);
                self.fixed(8)?;
                for _ in 0..=schedules {
                    self.golomb()?;
                    self.golomb()?;
                    self.fixed(1)?;
                }
                self.fixed(20)?;
            }
        }
        if timed {
            self.fixed(1)?;
        }
        self.fixed(1)?;
        Some(())
    }

    /// Restrictions with the values that apply when there are none.
    fn unrestricted(&mut self) {
        self.write(1, 1);
        self.write(1, 1);
        self.write_golomb(2);
        self.write_golomb(1);
        self.write_golomb(16);
        self.write_golomb(16);
    }

    fn finish(mut self) -> Vec<u8> {
        self.write(1, 1);
        self.out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A 1080p High header, with the restrictions given.
    fn header(description: bool, restriction: Option<(u32, u32)>) -> Vec<u8> {
        let mut bits = Copier::new(&[]);
        bits.write(100, 8);
        bits.write(0, 8);
        bits.write(42, 8);
        for value in [0, 1, 0, 0] {
            bits.write_golomb(value);
        }
        bits.write(0, 2);
        // Frame numbers, order type 2, two references.
        for value in [4, 2, 2] {
            bits.write_golomb(value);
        }
        bits.write(0, 1);
        bits.write_golomb(119);
        bits.write_golomb(67);
        bits.write(0b111, 3);
        for value in [0, 0, 0, 4] {
            bits.write_golomb(value);
        }
        bits.write(u32::from(description), 1);
        if description {
            bits.write(0, 2);
            // Colours and a frame rate, whose zeroes need escaping.
            bits.write(0b11_0101, 6);
            bits.write(0x0001_0101, 24);
            bits.write(0, 1);
            bits.write(1, 1);
            bits.write(1, 32);
            bits.write(120, 32);
            bits.write(1, 1);
            bits.write(0, 3);
            bits.write(u32::from(restriction.is_some()), 1);
            if let Some((reordered, buffered)) = restriction {
                bits.write(1, 1);
                for value in [2, 1, 16, 16, reordered, buffered] {
                    bits.write_golomb(value);
                }
            }
        }
        let mut unit = vec![0x67];
        unit.extend(with_escapes(&bits.finish()));
        unit
    }

    #[test]
    fn every_header_ends_up_with_the_same_promise() {
        for (description, restriction) in [
            (false, None),
            (true, None),
            (true, Some((0, 2))),
            (true, Some((2, 4))),
        ] {
            let (new, before) = rewrite_sps(&header(description, restriction)).expect("header");
            assert_eq!((before.profile, before.references), (100, 2));
            assert_eq!(before.restriction, restriction);
            let (again, after) = rewrite_sps(&new).expect("new header");
            assert_eq!(after.restriction, Some((0, 3)));
            assert_eq!(again, new);
        }
        let (new, _) = rewrite_sps(&header(true, None)).expect("header");
        assert_eq!(new, header(true, Some((0, 3))));
    }

    #[test]
    fn only_the_header_of_a_picture_changes() {
        let mut picture = vec![0, 0, 0, 1, 9, 0x10, 0, 0, 0, 1];
        picture.extend(header(true, None));
        let rest = [
            0, 0, 0, 1, 0x68, 0xce, 0x3c, 0x80, 0, 0, 1, 0x65, 0x88, 0, 0, 1, 0x67,
        ];
        picture.extend(rest);
        let (new, _) = promise_ordered_pictures(&picture).expect("changed");
        assert_eq!(new[..10], picture[..10]);
        assert!(new.ends_with(&rest));
        assert_eq!(new[10..new.len() - rest.len()], header(true, Some((0, 3))));
    }

    #[test]
    fn anything_else_is_left_alone() {
        for stream in [
            &[][..],
            &[0, 0, 1],
            &[0, 0, 1, 0x41, 0x9a, 0x02],
            &[0, 0, 1, 0x67],
            &[0, 0, 1, 0x67, 0x64, 0, 0x2a],
            &[0, 0, 1, 0x67, 0, 0, 0, 0, 0, 0, 0, 0, 0],
        ] {
            assert_eq!(promise_ordered_pictures(stream), None);
        }
    }
}
