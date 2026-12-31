//! The hook log line format, shared by the hook and `why-installed`.

use std::fmt;

/// The first field of every line this code writes.
const VERSION: &[u8] = b"3";

/// The furthest from UTC an offset is taken to be, in seconds: a day.
pub const MAX_OFFSET: i32 = 86_400;

/// One install, as the hook recorded it.
#[derive(Debug, PartialEq)]
pub struct HookLine {
    pub time: i64,
    /// Seconds ahead of UTC that local time was, if that is known.
    pub offset: Option<i32>,
    pub uid: u32,
    /// The size of apt's history log in bytes when the hook ran, which is where
    /// apt's entry will start, if it is known.
    pub position: Option<u64>,
    pub folder: Vec<u8>,
    pub command: Vec<u8>,
}

/// Why a line could not be read.
#[derive(Debug, PartialEq)]
pub enum DecodeError {
    UnknownVersion,
    MissingField,
    BadNumber,
    BadEscape,
}

impl fmt::Display for DecodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            DecodeError::UnknownVersion => "unknown log line version",
            DecodeError::MissingField => "log line has too few fields",
            DecodeError::BadNumber => "log line has a bad time, offset, user ID or position",
            DecodeError::BadEscape => "log line is badly escaped",
        })
    }
}

impl std::error::Error for DecodeError {}

impl HookLine {
    /// Writes the line, ending with one newline.
    #[must_use]
    pub fn encode(&self) -> Vec<u8> {
        let mut line = VERSION.to_vec();
        let offset = self.offset.map(|offset| offset.to_string());
        let offset = offset.as_deref().unwrap_or_default();
        let position = self.position.map(|position| position.to_string());
        let position = position.as_deref().unwrap_or_default();
        let numbers = format!("\t{}\t{offset}\t{}\t{position}\t", self.time, self.uid);
        line.extend_from_slice(numbers.as_bytes());
        escape(&self.folder, &mut line);
        line.push(b'\t');
        escape(&self.command, &mut line);
        line.push(b'\n');
        line
    }

    /// Reads one line, with or without its newline.
    ///
    /// # Errors
    ///
    /// Returns a [`DecodeError`] if the line is not one that version 3
    /// allows. Those of older hooks are not.
    pub fn decode(line: &[u8]) -> Result<HookLine, DecodeError> {
        let line = line.strip_suffix(b"\n").unwrap_or(line);
        let mut fields = line.split(|&byte| byte == b'\t');
        // The version comes first: a later format may differ in everything else.
        if fields.next() != Some(VERSION) {
            return Err(DecodeError::UnknownVersion);
        }
        if line.contains(&b'\n') {
            return Err(DecodeError::BadEscape);
        }
        let (Some(time), Some(written), Some(uid), Some(position), Some(folder), Some(command)) = (
            fields.next(),
            fields.next(),
            fields.next(),
            fields.next(),
            fields.next(),
            fields.next(),
        ) else {
            return Err(DecodeError::MissingField);
        };
        // Tabs inside a field are always escaped, so there is no further field.
        if fields.next().is_some() {
            return Err(DecodeError::BadEscape);
        }
        Ok(HookLine {
            time: number(time)?,
            offset: offset(written)?,
            uid: number(uid)?,
            position: Some(position)
                .filter(|field| !field.is_empty())
                .map(number)
                .transpose()?,
            folder: unescape(folder)?,
            command: unescape(command)?,
        })
    }
}

/// Reads the offset field. It is empty if the hook did not know the offset.
fn offset(field: &[u8]) -> Result<Option<i32>, DecodeError> {
    if field.is_empty() {
        return Ok(None);
    }
    let offset: i32 = number(field)?;
    if offset.unsigned_abs() > MAX_OFFSET.unsigned_abs() {
        return Err(DecodeError::BadNumber);
    }
    Ok(Some(offset))
}

/// Appends `field` to `line` with no raw tab, newline or invalid UTF-8.
fn escape(field: &[u8], line: &mut Vec<u8>) {
    for chunk in field.utf8_chunks() {
        for &byte in chunk.valid().as_bytes() {
            match byte {
                b'\\' => line.extend_from_slice(b"\\\\"),
                b'\t' => line.extend_from_slice(b"\\t"),
                b'\n' => line.extend_from_slice(b"\\n"),
                _ => line.push(byte),
            }
        }
        for byte in chunk.invalid() {
            line.extend_from_slice(format!("\\x{byte:02x}").as_bytes());
        }
    }
}

/// The reverse of [`escape`].
fn unescape(field: &[u8]) -> Result<Vec<u8>, DecodeError> {
    let mut bytes = field.iter().copied();
    let mut plain = Vec::with_capacity(field.len());
    while let Some(byte) = bytes.next() {
        if byte != b'\\' {
            plain.push(byte);
            continue;
        }
        plain.push(match bytes.next() {
            Some(b'\\') => b'\\',
            Some(b't') => b'\t',
            Some(b'n') => b'\n',
            Some(b'x') => (hex_digit(bytes.next())? << 4) | hex_digit(bytes.next())?,
            _ => return Err(DecodeError::BadEscape),
        });
    }
    Ok(plain)
}

/// The value of one hexadecimal digit of a `\xNN` escape.
fn hex_digit(byte: Option<u8>) -> Result<u8, DecodeError> {
    byte.and_then(|byte| char::from(byte).to_digit(16))
        .and_then(|digit| u8::try_from(digit).ok())
        .ok_or(DecodeError::BadEscape)
}

/// Reads a whole field as a number, spelled as [`HookLine::encode`] writes it.
fn number<T: std::str::FromStr + ToString>(field: &[u8]) -> Result<T, DecodeError> {
    std::str::from_utf8(field)
        .ok()
        .and_then(|text| text.parse().ok())
        .filter(|value: &T| value.to_string().as_bytes() == field)
        .ok_or(DecodeError::BadNumber)
}

#[cfg(test)]
mod tests {
    use super::{DecodeError, HookLine};

    fn line(folder: &[u8], command: &[u8]) -> HookLine {
        HookLine {
            time: 1_773_498_030,
            offset: Some(-14_400),
            uid: 1000,
            position: Some(5_120),
            folder: folder.to_vec(),
            command: command.to_vec(),
        }
    }

    #[test]
    fn encodes_fields_in_order() {
        let encoded = line(b"/home/sam/my project", b"apt install hello").encode();
        assert_eq!(
            encoded,
            b"3\t1773498030\t-14400\t1000\t5120\t/home/sam/my project\tapt install hello\n"
        );
    }

    #[test]
    fn round_trips_awkward_bytes() {
        let original = line(
            b"/home/sam/a\tb\nc\\d\xffe/caf\xc3\xa9",
            b"apt install \\n \\x41 hello",
        );
        let encoded = original.encode();
        // One newline splits the line in two, and six tabs split it in seven.
        assert_eq!(encoded.split(|&byte| byte == b'\n').count(), 2);
        assert_eq!(encoded.split(|&byte| byte == b'\t').count(), 7);
        // Only the byte that is not UTF-8 is written in hexadecimal.
        assert_eq!(
            encoded,
            b"3\t1773498030\t-14400\t1000\t5120\t/home/sam/a\\tb\\nc\\\\d\\xffe/caf\xc3\xa9\t\
              apt install \\\\n \\\\x41 hello\n"
        );
        assert_eq!(HookLine::decode(&encoded), Ok(original));
        let without_newline = encoded.strip_suffix(b"\n").unwrap();
        assert_eq!(
            HookLine::decode(without_newline),
            HookLine::decode(&encoded)
        );
    }

    #[test]
    fn reads_each_position() {
        for (position, written) in [
            (None, ""),
            (Some(0), "0"),
            (Some(4_294_967_296), "4294967296"),
            (Some(u64::MAX), "18446744073709551615"),
        ] {
            let original = HookLine {
                position,
                ..line(b"/home/sam/web", b"apt install hello")
            };
            let encoded = original.encode();
            let expected = format!(
                "3\t1773498030\t-14400\t1000\t{written}\t/home/sam/web\tapt install hello\n"
            );
            assert_eq!(encoded, expected.as_bytes(), "{position:?}");
            assert_eq!(HookLine::decode(&encoded), Ok(original), "{position:?}");
        }
    }

    #[test]
    fn reads_each_offset() {
        for (offset, written) in [
            (None, ""),
            (Some(0), "0"),
            (Some(19_800), "19800"),
            (Some(-86_400), "-86400"),
            (Some(86_400), "86400"),
        ] {
            let original = HookLine {
                offset,
                ..line(b"/home/sam/web", b"apt install hello")
            };
            let encoded = original.encode();
            let expected =
                format!("3\t1773498030\t{written}\t1000\t5120\t/home/sam/web\tapt install hello\n");
            assert_eq!(encoded, expected.as_bytes(), "{offset:?}");
            assert_eq!(HookLine::decode(&encoded), Ok(original), "{offset:?}");
        }
    }

    #[test]
    fn rejects_bad_numbers() {
        use DecodeError::{BadEscape, BadNumber, MissingField};

        let cases: &[(&[u8], DecodeError)] = &[
            (b"3\t1\t0\t2\t9\t/a\n", MissingField),
            (b"3\t1\t0\t2\t9\t/a\tb\tc\n", BadEscape),
            (b"3\t\t0\t2\t9\t/a\tb\n", BadNumber),
            (b"3\t1\t86401\t2\t9\t/a\tb\n", BadNumber),
            (b"3\t1\t-86401\t2\t9\t/a\tb\n", BadNumber),
            (b"3\t1\t+0\t2\t9\t/a\tb\n", BadNumber),
            (b"3\t1\t-0\t2\t9\t/a\tb\n", BadNumber),
            (b"3\t1\t0100\t2\t9\t/a\tb\n", BadNumber),
            (b"3\t1\t0.5\t2\t9\t/a\tb\n", BadNumber),
            (b"3\t1\tx\t2\t9\t/a\tb\n", BadNumber),
            (b"3\t1\t0\t2\t-1\t/a\tb\n", BadNumber),
            (b"3\t1\t0\t2\t-0\t/a\tb\n", BadNumber),
            (b"3\t1\t0\t2\t+9\t/a\tb\n", BadNumber),
            (b"3\t1\t0\t2\t09\t/a\tb\n", BadNumber),
            (b"3\t1\t0\t2\t 9\t/a\tb\n", BadNumber),
            (b"3\t1\t0\t2\tx\t/a\tb\n", BadNumber),
            (b"3\t1\t0\t2\t18446744073709551616\t/a\tb\n", BadNumber),
        ];
        for (input, expected) in cases {
            assert_eq!(
                HookLine::decode(input).as_ref(),
                Err(expected),
                "input: {}",
                input.escape_ascii()
            );
        }
    }

    #[test]
    fn rejects_bad_lines() {
        use DecodeError::{BadEscape, BadNumber, MissingField, UnknownVersion};

        let cases: &[(&[u8], DecodeError)] = &[
            // The lines of older hooks.
            (b"1\t1\t2\t/a\tb\n", UnknownVersion),
            (b"2\t1\t0\t2\t/a\tb\n", UnknownVersion),
            (b"4\t1\t0\t2\t9\t/a\tb\n", UnknownVersion),
            // The version is checked before anything else.
            (b"4\tabc\\", UnknownVersion),
            (b"4\t1\n2\t3\t4\t5\t6\t7\n\n", UnknownVersion),
            (b"", UnknownVersion),
            (b"\n", UnknownVersion),
            (b"3", MissingField),
            (b"3\t1\t0\t2\n", MissingField),
            (b"3\tabc\t\t2\t\t/a\tb\n", BadNumber),
            (b"3\t\t\t2\t\t/a\tb\n", BadNumber),
            (b"3\t1\t\t-2\t\t/a\tb\n", BadNumber),
            (b"3\t1\t\t4294967296\t\t/a\tb\n", BadNumber),
            (b"3\t1\t\t2\t\t/a\tb\\\n", BadEscape),
            (b"3\t1\t\t2\t\t/a\\\tb\n", BadEscape),
            (b"3\t1\t\t2\t\t/a\\q\tb\n", BadEscape),
            (b"3\t1\t\t2\t\t/a\tb\\x\n", BadEscape),
            (b"3\t1\t\t2\t\t/a\tb\\x4\n", BadEscape),
            (b"3\t1\t\t2\t\t/a\tb\\x+f\n", BadEscape),
            (b"3\t1\t\t2\t\t/a\tb\\xfg\n", BadEscape),
            (b"3\t1\t\t2\t\t/a\tb\tc\n", BadEscape),
            (b"3\t1\t\t2\t\t/a\tb\n\n", BadEscape),
            (b"3\t1\t\t2\t\t/a\nb\tc\n", BadEscape),
        ];
        for (input, expected) in cases {
            let error = HookLine::decode(input).expect_err("the line is bad");
            assert_eq!(&error, expected, "input: {}", input.escape_ascii());
            let error: &dyn std::error::Error = &error;
            assert_ne!(error.to_string(), "");
        }
    }

    /// A small xorshift generator, so a failure can be run again from its seed.
    struct Random(u64);

    impl Random {
        fn next(&mut self) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0
        }

        /// A number from 0 up to `limit`, or 0 if `limit` is 0.
        fn below(&mut self, limit: usize) -> usize {
            let value = usize::try_from(self.next() >> 32).unwrap();
            value.checked_rem(limit).unwrap_or(0)
        }

        /// Any byte, favouring the ones that mean something in a log line.
        fn byte(&mut self) -> u8 {
            const SPECIAL: &[u8] = b"\\\t\ntnx019afg+-\xc3\xa9\xff";
            if self.below(2) == 0 {
                SPECIAL[self.below(SPECIAL.len())]
            } else {
                self.next().to_le_bytes()[0]
            }
        }

        fn bytes(&mut self, limit: usize) -> Vec<u8> {
            (0..self.below(limit)).map(|_| self.byte()).collect()
        }

        /// A valid line with a few bytes replaced, added or removed.
        fn nearly_valid(&mut self) -> Vec<u8> {
            let mut bytes = HookLine {
                time: i64::from_le_bytes(self.next().to_le_bytes()),
                offset: (self.below(2) == 0).then(|| {
                    let above = i32::try_from(self.below(172_801)).unwrap();
                    above.checked_sub(86_400).unwrap()
                }),
                uid: u32::try_from(self.next() >> 32).unwrap(),
                position: (self.below(2) == 0).then(|| self.next()),
                folder: self.bytes(24),
                command: self.bytes(24),
            }
            .encode();
            for _ in 0..self.below(4) {
                let at = self.below(bytes.len());
                match self.below(4) {
                    0 => bytes.insert(at, self.byte()),
                    1 => bytes.truncate(at),
                    2 if !bytes.is_empty() => bytes[at] = self.byte(),
                    _ if !bytes.is_empty() => drop(bytes.remove(at)),
                    _ => {}
                }
            }
            bytes
        }
    }

    #[test]
    fn never_panics_on_random_input() {
        const SEED: u64 = 0x5eed_1234_abcd_0001;
        let mut random = Random(SEED);
        for round in 0..10_000 {
            // A panic anywhere in the round, also while making the input or
            // writing what was read, must say how to repeat it.
            let context = format!("seed {SEED:#x}, round {round}");
            let made = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                if round % 2 == 0 {
                    random.bytes(64)
                } else {
                    random.nearly_valid()
                }
            }));
            let Ok(input) = made else {
                panic!("making the input panicked: {context}");
            };
            let checked = std::panic::catch_unwind(|| {
                // Whatever is accepted must be written and read back unchanged.
                if let Ok(accepted) = HookLine::decode(&input) {
                    let again = HookLine::decode(&accepted.encode());
                    assert_eq!(again, Ok(accepted));
                }
            });
            assert!(checked.is_ok(), "{context}, input {}", input.escape_ascii());
        }
    }
}
