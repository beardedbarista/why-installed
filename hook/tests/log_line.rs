//! The edges of the hook log line, through its public interface.

use hook::DecodeError::{self, BadEscape, BadNumber, MissingField, UnknownVersion};
use hook::HookLine;

fn line(time: i64, uid: u32, folder: &[u8], command: &[u8]) -> HookLine {
    HookLine {
        time,
        offset: None,
        uid,
        position: None,
        folder: folder.to_vec(),
        command: command.to_vec(),
    }
}

/// A line with no offset and no position, made of these four fields, exactly as
/// given.
fn raw(time: &[u8], uid: &[u8], folder: &[u8], command: &[u8]) -> Vec<u8> {
    let mut bytes = [&b"3"[..], time, b"", uid, b"", folder, command].join(&b'\t');
    bytes.push(b'\n');
    bytes
}

fn assert_error(input: &[u8], expected: &DecodeError) {
    assert_eq!(
        HookLine::decode(input).as_ref(),
        Err(expected),
        "input: {}",
        input.escape_ascii()
    );
}

/// Checks the shape of the written line and reads it back, with and without its
/// newline.
fn assert_round_trips(original: &HookLine) {
    let encoded = original.encode();
    let shown = encoded.escape_ascii();
    let body = encoded.strip_suffix(b"\n").unwrap_or_default();
    assert!(encoded.ends_with(b"\n"), "no final newline: {shown}");
    assert!(!body.contains(&b'\n'), "a second newline: {shown}");
    assert_eq!(body.split(|&byte| byte == b'\t').count(), 7, "{shown}");
    assert!(std::str::from_utf8(body).is_ok(), "not UTF-8: {shown}");
    assert_eq!(HookLine::decode(&encoded).as_ref(), Ok(original), "{shown}");
    assert_eq!(HookLine::decode(body).as_ref(), Ok(original), "{shown}");
}

#[test]
fn round_trips_every_byte_value() {
    for byte in 0..=u8::MAX {
        assert_round_trips(&line(0, 0, &[byte], &[b'a', byte, byte, b'b']));
    }
    let up: Vec<u8> = (0..=u8::MAX).collect();
    let down: Vec<u8> = (0..=u8::MAX).rev().collect();
    assert_round_trips(&line(0, 0, &up, &down));
}

#[test]
fn round_trips_awkward_fields() {
    let fields: &[&[u8]] = &[
        b"",
        // Text that looks like an escape.
        b"\\t",
        b"\\n",
        b"\\x41",
        b"\\",
        b"end\\",
        b"end\n",
        b"end\t",
        b"end\r",
        // Cut short, overlong, a surrogate and past the last code point.
        b"\xc3",
        b"\xe2\x82",
        b"\xf0\x9f\x98",
        b"\xc0\xaf",
        b"\xe0\x80\xaf",
        b"\xed\xa0\x80",
        b"\xf4\x90\x80\x80",
        "caf\u{e9} \u{20ac} \u{1f600}".as_bytes(),
    ];
    // Side by side, so that one field cannot spill into the next.
    for folder in fields {
        for command in fields {
            assert_round_trips(&line(0, 0, folder, command));
        }
    }
    let long_text = b"a\\\t\n\xc3\xa9".repeat(100_000);
    let long_binary = vec![0xff; 100_000];
    assert_round_trips(&line(0, 0, &long_text, &long_binary));
}

#[test]
fn round_trips_the_smallest_and_largest_numbers() {
    for position in [0, u64::MAX] {
        assert_round_trips(&HookLine {
            position: Some(position),
            ..line(0, 0, b"/home/kim", b"apt install hello")
        });
    }
    for time in [i64::MIN, -1_773_498_030, -1, 0, i64::MAX] {
        for uid in [0, u32::MAX] {
            assert_round_trips(&line(time, uid, b"/home/kim", b"apt install hello"));
        }
    }
    assert_eq!(
        line(i64::MIN, u32::MAX, b"", b"").encode(),
        b"3\t-9223372036854775808\t\t4294967295\t\t\t\n"
    );
}

#[test]
fn writes_hexadecimal_only_for_bytes_that_are_not_utf8() {
    let cases: &[(&[u8], &[u8])] = &[
        (b"a\rb\0c", b"a\rb\0c"),
        (b"caf\xc3\xa9", b"caf\xc3\xa9"),
        (b"\\x41", b"\\\\x41"),
        (b"\xe2\x82", b"\\xe2\\x82"),
        (b"\xc0\xaf", b"\\xc0\\xaf"),
        (b"\xed\xa0\x80", b"\\xed\\xa0\\x80"),
        (b"\xc3\xc3\xa9\\", b"\\xc3\xc3\xa9\\\\"),
    ];
    for (field, written) in cases {
        assert_eq!(
            line(0, 0, field, field).encode(),
            raw(b"0", b"0", written, written),
            "field: {}",
            field.escape_ascii()
        );
    }
}

#[test]
fn rejects_a_wrong_version_or_field_count() {
    let cases: &[(&[u8], DecodeError)] = &[
        (b"", UnknownVersion),
        (b"\n", UnknownVersion),
        (b"\n\n", UnknownVersion),
        (b"\t1\t\t2\t\t/a\tb\n", UnknownVersion),
        (b"03\t1\t\t2\t\t/a\tb\n", UnknownVersion),
        (b"30\t1\t\t2\t\t/a\tb\n", UnknownVersion),
        (b"3 \t1\t\t2\t\t/a\tb\n", UnknownVersion),
        (b"\xef\xbb\xbf3\t1\t\t2\t\t/a\tb\n", UnknownVersion),
        (b"1\t1\t2\t/a\tb\n", UnknownVersion),
        (b"2\t1\t\t2\t/a\tb\n", UnknownVersion),
        (b"4\t\xff\\q\n\n\t\t\t\t\t\t", UnknownVersion),
        (b"3", MissingField),
        (b"3\n", MissingField),
        (b"3\t", MissingField),
        (b"3\t1", MissingField),
        (b"3\t1\t\t2", MissingField),
        (b"3\t1\t\t2\t", MissingField),
        (b"3\t1\t\t2\t\t/a", MissingField),
        (b"3\t1\t\t2\t\t/a\n", MissingField),
        (b"3\t1\t\t2\t\t/a\tb\t", BadEscape),
        (b"3\t1\t\t2\t\t/a\tb\t\n", BadEscape),
        (b"3\t1\t\t2\t\t/a\tb\tc\td\n", BadEscape),
        (b"3\t1\t\t2\t\t/a\tb\n\n", BadEscape),
        (b"3\t1\t\t2\t\t/a\tb\nc\n", BadEscape),
        (b"3\t1\n2\t\t2\t\t/a\tb\n", BadEscape),
        (b"3\t1\t\t2\n\t\t/a\tb\n", BadEscape),
        (b"3\t1\t\t2\t\t/a\n\tb\n", BadEscape),
    ];
    for (input, expected) in cases {
        assert_error(input, expected);
    }
}

#[test]
fn rejects_numbers_that_are_not_numbers_or_do_not_fit() {
    let neither: &[&[u8]] = &[
        b"",
        b"+",
        b"-",
        b"--5",
        b"+-5",
        b"5-",
        b" 5",
        b"5 ",
        b"5\r",
        b"5\0",
        b"5.0",
        b"5e3",
        b"0x5",
        b"1_000",
        b"\xff",
        // An Arabic-Indic five and a full-width five.
        "\u{665}".as_bytes(),
        "\u{ff15}".as_bytes(),
    ];
    for number in neither {
        assert_error(&raw(number, b"0", b"/a", b"b"), &BadNumber);
        assert_error(&raw(b"0", number, b"/a", b"b"), &BadNumber);
    }
    for time in [&b"9223372036854775808"[..], b"-9223372036854775809"] {
        assert_error(&raw(time, b"0", b"/a", b"b"), &BadNumber);
    }
    for uid in [&b"4294967296"[..], b"-1"] {
        assert_error(&raw(b"0", uid, b"/a", b"b"), &BadNumber);
    }
}

/// `encode` never writes a plus sign, a leading zero or a minus zero, so a line
/// that holds one is damaged.
#[test]
fn rejects_numbers_it_would_never_write() {
    let times = ["+5", "+0", "007", "00", "-0", "-007"].map(|time| (time, "0"));
    let uids = ["+5", "+0", "007", "00"].map(|uid| ("0", uid));
    let accepted: Vec<String> = times
        .into_iter()
        .chain(uids)
        .filter_map(|(time, uid)| {
            let input = raw(time.as_bytes(), uid.as_bytes(), b"/a", b"b");
            match HookLine::decode(&input) {
                Err(BadNumber) => None,
                other => Some(format!("time {time:?}, uid {uid:?} gave {other:?}")),
            }
        })
        .collect();
    assert_eq!(accepted.join("\n"), "");
}

#[test]
fn rejects_every_bad_escape() {
    let mut bad: Vec<Vec<u8>> = (0..=u8::MAX)
        .filter(|byte| !b"\\tnx".contains(byte))
        .map(|byte| vec![b'a', b'\\', byte, b'z'])
        .collect();
    let cut_short_or_not_hexadecimal: &[&[u8]] = &[
        b"\\", b"\\\\\\", b"\\x", b"\\x4", b"\\xZZ", b"\\x4Z", b"\\xZ4", b"\\x+4", b"\\x 4",
        b"\\x\\n", b"\\x4\\n",
    ];
    bad.extend(
        cut_short_or_not_hexadecimal
            .iter()
            .map(|field| field.to_vec()),
    );
    for field in &bad {
        assert_error(&raw(b"0", b"0", field, b"b"), &BadEscape);
        assert_error(&raw(b"0", b"0", b"/a", field), &BadEscape);
    }
}
