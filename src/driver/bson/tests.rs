use super::*;
use flate2::{Compression, write::GzEncoder};
use serde_json::json;
use std::fs::File;
use std::io::{Cursor, Write};
use std::path::PathBuf;

/// A document of elements
fn doc(elements: &[Vec<u8>]) -> Vec<u8> {
    let body = elements.concat();
    let mut bytes = (body.len() as i32 + 5).to_le_bytes().to_vec();
    bytes.extend(body);
    bytes.push(0);
    bytes
}

fn element(kind: u8, name: &str, value: &[u8]) -> Vec<u8> {
    [&[kind], name.as_bytes(), &[0], value].concat()
}

/// A length, the bytes, a zero
fn string(text: &[u8]) -> Vec<u8> {
    [&(text.len() as i32 + 1).to_le_bytes()[..], text, &[0]].concat()
}

fn binary(subtype: u8, data: &[u8]) -> Vec<u8> {
    [&(data.len() as i32).to_le_bytes()[..], &[subtype], data].concat()
}

fn unhex(text: &str) -> Vec<u8> {
    (0..text.len()).step_by(2).map(|at| u8::from_str_radix(&text[at..at + 2], 16).unwrap()).collect()
}

fn documents(bytes: Vec<u8>) -> Bson {
    Bson::new(Box::new(Cursor::new(bytes)), Arc::default())
}

/// Every document of the bytes, or the error
fn all(bytes: Vec<u8>) -> Result<Vec<Value>> {
    let mut documents = documents(bytes);
    let mut all = Vec::new();
    while let Some(document) = documents.next_document()? {
        all.push(Value::Object(document));
    }
    Ok(all)
}

fn one(elements: &[Vec<u8>]) -> Value {
    let mut all = all(doc(elements)).unwrap();
    assert_eq!(all.len(), 1);
    all.remove(0)
}

fn error(bytes: Vec<u8>) -> String {
    format!("{:#}", all(bytes).unwrap_err())
}

fn file(name: &str, bytes: &[u8]) -> PathBuf {
    let path = std::env::temp_dir().join(format!("bni-{}-{name}", std::process::id()));
    File::create(&path).unwrap().write_all(bytes).unwrap();
    path
}

fn gzip(bytes: &[u8]) -> Vec<u8> {
    let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
    encoder.write_all(bytes).unwrap();
    encoder.finish().unwrap()
}

#[test]
fn every_type_becomes_plain_json() {
    let scope = doc(&[element(0x10, "x", &1i32.to_le_bytes())]);
    let code = string(b"f()");
    let with_scope = [&(4 + code.len() as i32 + scope.len() as i32).to_le_bytes()[..], &code, &scope].concat();
    let uuid = unhex("00112233445566778899aabbccddeeff");
    let document = one(&[
        element(0x07, "_id", &unhex("507f1f77bcf86cd799439011")),
        element(0x01, "double", &1.5f64.to_le_bytes()),
        element(0x01, "whole", &2f64.to_le_bytes()),
        element(0x01, "nan", &f64::NAN.to_le_bytes()),
        element(0x01, "up", &f64::INFINITY.to_le_bytes()),
        element(0x01, "down", &f64::NEG_INFINITY.to_le_bytes()),
        element(0x02, "string", &string("héllo\0мир".as_bytes())),
        element(0x03, "object", &doc(&[element(0x02, "z", &string(b"1")), element(0x02, "a", &string(b""))])),
        element(0x04, "array", &doc(&[element(0x10, "0", &7i32.to_le_bytes()), element(0x0a, "1", &[])])),
        element(0x05, "bytes", &binary(0, &[0, 255, 16])),
        element(0x05, "old", &binary(2, &[2, 0, 0, 0, 0xab, 0xcd])),
        element(0x05, "uuid3", &binary(3, &uuid)),
        element(0x05, "uuid4", &binary(4, &uuid)),
        element(0x05, "md5", &binary(5, &uuid)),
        element(0x05, "short", &binary(4, &[1])),
        element(0x06, "undefined", &[]),
        element(0x08, "yes", &[1]),
        element(0x08, "no", &[0]),
        element(0x09, "at", &1_704_164_645_006i64.to_le_bytes()),
        element(0x0a, "null", &[]),
        element(0x0b, "regex", b"^a/b$\0im\0"),
        element(0x0c, "pointer", &[string(b"db.users"), unhex("0102030405060708090a0b0c")].concat()),
        element(0x0d, "code", &string(b"x => x")),
        element(0x0e, "symbol", &string(b"sym")),
        element(0x0f, "scoped", &with_scope),
        element(0x10, "int", &(-5i32).to_le_bytes()),
        element(0x11, "timestamp", &[2, 0, 0, 0, 0, 0, 0, 0x80]),
        element(0x12, "long", &i64::MIN.to_le_bytes()),
        element(0x13, "price", &unhex("d0070000000000000000000000003a30")),
        element(0xff, "min", &[]),
        element(0x7f, "max", &[]),
    ]);
    let expected = json!({
        "_id": "507f1f77bcf86cd799439011",
        "double": 1.5,
        "whole": 2.0,
        "nan": "NaN",
        "up": "Infinity",
        "down": "-Infinity",
        "string": "héllo\0мир",
        "object": { "z": "1", "a": "" },
        "array": [7, null],
        "bytes": "00ff10",
        "old": "abcd",
        "uuid3": "00112233-4455-6677-8899-aabbccddeeff",
        "uuid4": "00112233-4455-6677-8899-aabbccddeeff",
        "md5": "00112233445566778899aabbccddeeff",
        "short": "01",
        "undefined": null,
        "yes": true,
        "no": false,
        "at": "2024-01-02T03:04:05.006Z",
        "null": null,
        "regex": "/^a/b$/im",
        "pointer": { "$ref": "db.users", "$id": "0102030405060708090a0b0c" },
        "code": "x => x",
        "symbol": "sym",
        "scoped": "f()",
        "int": -5,
        "timestamp": { "t": 2_147_483_648u32, "i": 2 },
        "long": i64::MIN,
        "price": "2.000",
        "min": "MinKey",
        "max": "MaxKey",
    });
    // As text, so that the order of keys counts too
    assert_eq!(document.to_string(), expected.to_string());
}

#[test]
fn dates_of_every_year() {
    for (milliseconds, text) in [
        (0, "1970-01-01T00:00:00.000Z"),
        (-1, "1969-12-31T23:59:59.999Z"),
        (951_782_400_000, "2000-02-29T00:00:00.000Z"),
        (-62_167_219_200_000, "0000-01-01T00:00:00.000Z"),
        (-62_167_219_200_001, "-000001-12-31T23:59:59.999Z"),
        (253_402_300_799_999, "9999-12-31T23:59:59.999Z"),
        (253_402_300_800_000, "+010000-01-01T00:00:00.000Z"),
        (i64::MIN, "-292275055-05-16T16:47:04.192Z"),
        (i64::MAX, "+292278994-08-17T07:12:55.807Z"),
    ] {
        assert_eq!(datetime(milliseconds), text);
    }
    // Against chrono over the years 0000..9999
    let mut milliseconds = -62_167_219_200_000i64;
    while milliseconds < 253_402_300_800_000 {
        let expected = chrono::DateTime::from_timestamp_millis(milliseconds)
            .unwrap()
            .to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
        assert_eq!(datetime(milliseconds), expected);
        milliseconds += 7 * 86_400_000 * 13 + 3_723_004;
    }
}

/// The 16 bytes as the BSON corpus of the specification has them, and what MongoDB prints for them
#[test]
fn decimals_of_the_specification() {
    for (bytes, text) in [
        ("0000000000000000000000000000007c", "NaN"),
        ("000000000000000000000000000000fc", "NaN"),
        ("0000000000000000000000000000007e", "NaN"),
        ("120000000000000000000000000000fe", "NaN"),
        ("00000000000000000000000000000078", "Infinity"),
        ("000000000000000000000000000000f8", "-Infinity"),
        ("00000000000000000000000000004030", "0"),
        ("000000000000000000000000000040b0", "-0"),
        ("00000000000000000000000000003eb0", "-0.0"),
        ("00000000000000000000000000004630", "0E+3"),
        ("01000000000000000000000000004030", "1"),
        ("010000000000000000000000000040b0", "-1"),
        ("01000000000000000000000000004630", "1E+3"),
        ("0a000000000000000000000000003e30", "1.0"),
        ("d2040000000000000000000000003430", "0.001234"),
        ("d0070000000000000000000000003a30", "2.000"),
        // Where the notation turns scientific
        ("01000000000000000000000000003430", "0.000001"),
        ("01000000000000000000000000003230", "1E-7"),
        ("64000000000000000000000000003230", "0.0000100"),
        ("64000000000000000000000000002e30", "1.00E-7"),
        ("f2af967ed05c82de3297ff6fde3cfe2f", "1.234567890123456789012345678901234"),
        // The ends of the range
        ("01000000000000000000000000000000", "1E-6176"),
        ("000000000a5bc138938d44c64d31fe5f", "1.000000000000000000000000000000000E+6144"),
        ("ffffffff638e8d37c087adbe09edff5f", "9.999999999999999999999999999999999E+6144"),
        ("ffffffff638e8d37c087adbe09edffdf", "-9.999999999999999999999999999999999E+6144"),
        // Not canonical: more than 34 digits is a zero
        ("00000000648e8d37c087adbe09ed4130", "0"),
        ("0100000000000000000000000000106c", "0"),
    ] {
        let array: [u8; 16] = unhex(bytes).try_into().unwrap();
        assert_eq!(decimal::to_string(array), text, "{bytes}");
    }
}

#[test]
fn decimals_built_from_their_parts() {
    let built = |negative: bool, coefficient: u128, exponent: i32| {
        let bits = (u128::from(negative) << 127) | (((exponent + 6176) as u128) << 113) | coefficient;
        decimal::to_string(bits.to_le_bytes())
    };
    let long = 1_234_567_890_123_456_789_012_345_678_901_234u128;
    assert_eq!(built(false, long, 0), "1234567890123456789012345678901234");
    assert_eq!(built(true, long, -33), "-1.234567890123456789012345678901234");
    assert_eq!(built(false, long, -34), "0.1234567890123456789012345678901234");
    assert_eq!(built(false, long, -39), "0.000001234567890123456789012345678901234");
    assert_eq!(built(false, long, -40), "1.234567890123456789012345678901234E-7");
    assert_eq!(built(false, long, 1), "1.234567890123456789012345678901234E+34");
    assert_eq!(built(false, 12345, -2), "123.45");
    assert_eq!(built(false, 105, 2), "1.05E+4");
    assert_eq!(built(false, 10u128.pow(34) - 1, 0), "9".repeat(34));
    assert_eq!(built(false, 10u128.pow(34), 0), "0");
}

#[test]
fn bytes_that_are_not_utf8_are_kept() {
    let document = one(&[element(0x02, "s", &string(b"ab\xff\xfecd\xd0")), [&[0x10], &b"k\xc0\0"[..], &1i32.to_le_bytes()].concat()]);
    assert_eq!(document, json!({ "s": "ab\\xff\\xfecd\\xd0", "k\\xc0": 1 }));
}

#[test]
fn a_field_that_is_there_twice_is_kept() {
    let a = |value: i32| element(0x10, "a", &value.to_le_bytes());
    let document = one(&[a(1), element(0x10, "a#2", &9i32.to_le_bytes()), a(2), a(3)]);
    assert_eq!(document.to_string(), r#"{"a":1,"a#2":9,"a#3":2,"a#4":3}"#);
}

#[test]
fn documents_are_passed_over_and_read_on() {
    let number = |value: i32| doc(&[element(0x10, "n", &value.to_le_bytes())]);
    // Longer than the buffer
    let long = doc(&[element(0x02, "s", &string(&vec![b'x'; 700_000]))]);
    let bytes = [number(1), long.clone(), number(3), long, number(5)].concat();
    let end = bytes.len() as u64;
    let mut documents = documents(bytes);
    assert!(documents.skip_document().unwrap());
    assert!(documents.skip_document().unwrap());
    assert_eq!(documents.next_document().unwrap().unwrap()["n"], 3);
    assert_eq!(documents.next_document().unwrap().unwrap()["s"].as_str().unwrap().len(), 700_000);
    assert_eq!(documents.next_document().unwrap().unwrap()["n"], 5);
    assert!(!documents.skip_document().unwrap());
    assert!(documents.next_document().unwrap().is_none());
    assert_eq!(documents.offset, end);
}

#[test]
fn a_cut_file_names_the_document_and_the_byte() {
    let first = doc(&[element(0x10, "n", &1i32.to_le_bytes())]);
    let second = doc(&[element(0x02, "s", &string(b"hello"))]);
    let whole = [first.clone(), second].concat();
    // Anywhere but between two documents, reading or passing over
    for cut in 1..whole.len() {
        if cut == first.len() {
            continue;
        }
        let number = if cut < first.len() { 1 } else { 2 };
        let byte = if cut < first.len() { 0 } else { first.len() };
        let place = format!("document {number} at byte {byte}:");
        let message = error(whole[..cut].to_vec());
        assert!(message.contains(&place), "{cut}: {message}");

        let mut skipping = documents(whole[..cut].to_vec());
        let skipped = loop {
            match skipping.skip_document() {
                Ok(true) => {}
                other => break other,
            }
        };
        assert!(format!("{:#}", skipped.unwrap_err()).contains(&place), "{cut}");
    }
}

#[test]
fn damage_is_an_error() {
    let with_size = |size: i32| [&size.to_le_bytes()[..], &[0; 20]].concat();
    for size in [i32::MIN, -1, 0, 4, MAX_DOCUMENT as i32 + 1, i32::MAX] {
        assert!(error(with_size(size)).contains("a document cannot be"), "{size}");
    }
    // A length that is allowed and is not there
    assert!(error(with_size(MAX_DOCUMENT as i32)).contains("cut short"));

    let mut unended = doc(&[element(0x0a, "a", &[])]);
    *unended.last_mut().unwrap() = 1;
    assert!(error(unended).contains("does not end where its length says"));

    for (value, message) in [
        (element(0x42, "a", &[]), "unknown type 0x42"),
        (element(0x00, "a", &[]), "unknown type 0x00"),
        (element(0x10, "a", &[1, 2]), "past the end"),
        (element(0x08, "a", &[2]), "not a boolean"),
        (element(0x02, "a", &0i32.to_le_bytes()), "not a length"),
        (element(0x02, "a", &(-1i32).to_le_bytes()), "not a length"),
        (element(0x02, "a", &i32::MAX.to_le_bytes()), "past the end"),
        (element(0x02, "a", &[1, 0, 0, 0, 7]), "does not end"),
        (element(0x03, "a", &i32::MAX.to_le_bytes()), "past the end"),
        (element(0x03, "a", &[4, 0, 0, 0]), "not a length"),
        (element(0x03, "a", &[5, 0, 0, 0, 1]), "does not end"),
        (element(0x05, "a", &(-1i32).to_le_bytes()), "not a length"),
        (element(0x05, "a", &binary(2, &[9, 0, 0, 0, 1])), "do not agree"),
        (element(0x0f, "a", &[3, 0, 0, 0]), "not a length"),
        (element(0x0b, "a", b"abc"), "does not end"),
    ] {
        let text = error(doc(std::slice::from_ref(&value)));
        assert!(text.contains(message), "{value:?}: {text}");
        assert!(text.starts_with("document 1 at byte 0: field \"a\""), "{text}");
    }
    // A name that does not end
    assert!(error(doc(&[vec![0x0a, b'a', b'b']])).contains("a name does not end"));
}

#[test]
fn nesting_has_a_limit() {
    // Built from the inside, the lengths of the outer documents first
    let nested = |levels: usize, kind: u8| {
        let mut bytes = doc(&[]);
        for _ in 1..levels {
            bytes = doc(&[element(kind, "0", &bytes)]);
        }
        bytes
    };
    for kind in [0x03, 0x04] {
        assert_eq!(all(nested(MAX_DEPTH, kind)).unwrap().len(), 1);
        assert!(error(nested(MAX_DEPTH + 1, kind)).contains("nested more than"));
        assert!(error(nested(20_000, kind)).contains("nested more than"));
    }
}

#[test]
fn any_damaged_byte_does_not_panic() {
    let whole = doc(&[
        element(0x02, "s", &string(b"text")),
        element(0x04, "a", &doc(&[element(0x05, "0", &binary(2, &[1, 0, 0, 0, 9]))])),
        element(0x0b, "r", b"a\0i\0"),
        element(0x13, "d", &[1; 16]),
    ]);
    for at in 0..whole.len() {
        for byte in [0x00, 0x01, 0x04, 0x05, 0x7f, 0x80, 0xff] {
            let mut damaged = whole.clone();
            damaged[at] = byte;
            let _ = all(damaged);
        }
    }
}

#[test]
fn a_file_with_its_fields_and_a_gzipped_one() {
    let row = |id: i32, extra: Option<Vec<u8>>| {
        let mut elements = vec![element(0x10, "_id", &id.to_le_bytes())];
        elements.extend(extra);
        doc(&elements)
    };
    let bytes = [row(1, None), row(2, None), row(3, Some(element(0x02, "late", &string(b"yes"))))].concat();
    for (name, content) in [("rows.bson", bytes.clone()), ("rows.bson.gz", gzip(&bytes))] {
        let path = file(name, &content);
        let table = survey(&path, &Options::new(), 1).unwrap().remove(0);
        assert_eq!(table.headers, ["_id", "late"]);
        assert_eq!(table.rows, 3);

        let mut source = open(&path, &table.options).unwrap();
        assert!(source.skip_record().unwrap());
        assert!(source.skip_record().unwrap());
        let mut record = Vec::new();
        assert!(source.next_record(&mut record).unwrap());
        assert_eq!(record, [Some("3".to_string()), Some("yes".to_string())]);
        assert!(!source.next_record(&mut record).unwrap());
        assert_eq!(source.bytes_read(), content.len() as u64);
        drop(source);
        std::fs::remove_file(path).unwrap();
    }
}

#[test]
fn a_cut_gzipped_file_is_never_a_short_success() {
    let bytes = (0..50).flat_map(|n: i32| doc(&[element(0x10, "n", &n.to_le_bytes())])).collect::<Vec<_>>();
    let packed = gzip(&bytes);
    // Also the cuts in the trailer, after all the documents have come out
    for cut in 1..packed.len() {
        let path = file("cut.bson.gz", &packed[..cut]);
        let mut documents = reader(&path, &Options::new()).unwrap();
        let result = loop {
            match documents.next_document() {
                Ok(Some(_)) => {}
                other => break other,
            }
        };
        let message = format!("{:#}", result.expect_err(&format!("cut at {cut}")));
        assert!(message.contains("document ") && message.contains(" at byte "), "{message}");
        drop(documents);
        std::fs::remove_file(path).unwrap();
    }
}

/// Enough documents for the threads: the order is kept and what is wrong comes after what is before it
#[test]
fn batches_keep_the_order_and_the_place_of_an_error() {
    let mut inner = doc(&[]);
    for _ in 1..MAX_DEPTH {
        inner = doc(&[element(0x03, "d", &inner)]);
    }
    let number = |n: i32| doc(&[element(0x10, "n", &n.to_le_bytes())]);
    // Deep documents too, decoded on the stack of a thread
    let count = 3 * BATCH_DOCUMENTS as i32 + 100;
    let mut parts: Vec<Vec<u8>> = (0..count).map(|n| if n % 1000 == 999 { inner.clone() } else { number(n) }).collect();
    let bytes = parts.concat();

    let mut read = documents(bytes.clone());
    // Passing over in the middle of a batch
    for n in 0..count {
        if n % 3 == 0 || n % 1000 == 999 {
            assert!(read.skip_document().unwrap());
        } else {
            assert_eq!(read.next_document().unwrap().unwrap()["n"], n);
        }
    }
    assert!(read.next_document().unwrap().is_none());
    assert!(!read.skip_document().unwrap());
    assert_eq!(all(bytes).unwrap().len(), count as usize);

    // Damage in the values of one, then a cut file
    let place = |parts: &[Vec<u8>], number: usize| format!("document {number} at byte {}:", parts[..number - 1].concat().len());
    parts[5000][4] = 0x42;
    let cut = parts.concat();
    let cut = &cut[..cut.len() - 3];
    for (bytes, before, message) in [(cut.to_vec(), 5000, "unknown type 0x42"), (cut[100_000..].to_vec(), 0, "")] {
        let mut read = documents(bytes);
        let mut taken = 0;
        let error = loop {
            match read.next_document() {
                Ok(Some(_)) => taken += 1,
                Ok(None) => panic!("a short success"),
                Err(error) => break format!("{error:#}"),
            }
        };
        if !message.is_empty() {
            assert_eq!(taken, before);
            assert!(error.starts_with(&place(&parts, 5001)) && error.contains(message), "{error}");
        }
    }
    parts[5000][4] = 0x10;
    let whole = parts.concat();
    let error = error(whole[..whole.len() - 3].to_vec());
    assert!(error.starts_with(&place(&parts, count as usize)) && error.contains("cut short"), "{error}");
}
