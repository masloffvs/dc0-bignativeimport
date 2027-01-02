use super::*;
use serde_json::json;
use std::io::Write;
use std::path::PathBuf;

/// A file that is removed when the test is over
struct Temporary(PathBuf);

impl Temporary {
    fn new(name: &str, content: &[u8]) -> Self {
        let path = std::env::temp_dir().join(format!("bni-{}-{name}", std::process::id()));
        let file = std::fs::File::create(&path).unwrap();
        if name.ends_with(".gz") {
            let mut file = flate2::write::GzEncoder::new(file, Default::default());
            file.write_all(content).unwrap();
            file.finish().unwrap();
        } else {
            (&file).write_all(content).unwrap();
        }
        Self(path)
    }
}

impl Drop for Temporary {
    fn drop(&mut self) {
        std::fs::remove_file(&self.0).ok();
    }
}

fn all_of(documents: &mut dyn Documents) -> Result<Vec<Value>> {
    let mut all = Vec::new();
    while let Some(document) = documents.next_document()? {
        all.push(Value::Object(document));
    }
    // The end stays the end
    assert!(documents.next_document()?.is_none());
    assert!(!documents.skip_document()?);
    Ok(all)
}

fn read_within(name: &str, content: &[u8], limit: usize) -> Result<Vec<Value>> {
    let file = Temporary::new(name, content);
    all_of(&mut Json::open(&file.0, &Options::new(), limit)?)
}

fn read(name: &str, content: &str) -> Result<Vec<Value>> {
    read_within(name, content.as_bytes(), LIMIT)
}

fn error(name: &str, content: &str) -> String {
    format!("{:#}", read(name, content).unwrap_err())
}

fn two() -> Vec<Value> {
    vec![json!({ "a": 1, "b": "x}]\"{[\\" }), json!({ "a": 2, "b": { "c": [1, {}] } })]
}

const LINES: &str = "{\"a\":1,\"b\":\"x}]\\\"{[\\\\\"}\n{\"a\":2,\"b\":{\"c\":[1,{}]}}\n";
const ONE_LINE: &str = "[{\"a\":1,\"b\":\"x}]\\\"{[\\\\\"},{\"a\":2,\"b\":{\"c\":[1,{}]}}]";
const PRETTY: &str = "[\r\n  {\r\n    \"a\": 1,\r\n    \"b\": \"x}]\\\"{[\\\\\"\r\n  },\r\n  {\r\n    \"a\": 2,\r\n    \"b\": { \"c\": [ 1, {} ] }\r\n  }\r\n]\r\n";
const FOLLOWING: &str = "{\n  \"a\": 1,\n  \"b\": \"x}]\\\"{[\\\\\"\n}{\n  \"a\": 2,\n  \"b\": {\n    \"c\": [1, {}]\n  }\n}\n";

#[test]
fn every_layout() {
    for (name, content) in [("lines.ndjson", LINES), ("one.json", ONE_LINE), ("pretty.json", PRETTY), ("following.json", FOLLOWING)] {
        assert_eq!(read(name, content).unwrap(), two(), "{name}");
    }
    assert_eq!(read("none.json", "[]").unwrap(), Vec::<Value>::new());
    assert_eq!(read("empty.ndjson", "\n \n").unwrap(), Vec::<Value>::new());
}

#[test]
fn encodings_and_gzip() {
    let marked = format!("\u{feff}{LINES}");
    assert_eq!(read("bom.jsonl", &marked).unwrap(), two());
    assert_eq!(read_within("plain.jsonl.gz", LINES.as_bytes(), LIMIT).unwrap(), two());
    assert_eq!(read_within("bom.json.gz", marked.as_bytes(), LIMIT).unwrap(), two());
    let text = "\u{feff}[{\"name\":\"Петров 🚗\"}]\r\n";
    let little: Vec<u8> = text.encode_utf16().flat_map(u16::to_le_bytes).collect();
    let big: Vec<u8> = text.encode_utf16().flat_map(u16::to_be_bytes).collect();
    for (name, bytes) in [("le.json", &little), ("be.json", &big), ("le.json.gz", &little)] {
        assert_eq!(read_within(name, bytes, LIMIT).unwrap(), [json!({ "name": "Петров 🚗" })], "{name}");
    }
    let invalid = read_within("cp1251.json", b"{\"a\":\"\xcf\xe5\xf2\"}\n", LIMIT).unwrap_err();
    assert!(format!("{invalid:#}").contains("document 1"), "{invalid:#}");
}

#[test]
fn extended_json() {
    let text = r#"{
        "_id": { "$oid": "65A1b2c3d4e5f60718293a4b" },
        "iso": { "$date": "2024-03-01T12:00:00.5+03:00" },
        "old": { "$date": "2024-03-01T12:00:00.000+0300" },
        "millis": { "$date": 1709283600500 },
        "canonical": { "$date": { "$numberLong": "-1000" } },
        "int": { "$numberInt": "-7" },
        "long": { "$numberLong": "9007199254740993" },
        "double": { "$numberDouble": "1.0" },
        "nan": { "$numberDouble": "NaN" },
        "infinite": { "$numberDouble": "-Infinity" },
        "decimal": { "$numberDecimal": "1.10000000000000000000000000000000001" },
        "uuid": { "$binary": { "base64": "ABEiM0RVZneImaq7zN3u/w==", "subType": "04" } },
        "legacy_uuid": { "$binary": "ABEiM0RVZneImaq7zN3u/w==", "$type": "3" },
        "spelled": { "$uuid": "00112233-4455-6677-8899-AABBCCDDEEFF" },
        "bytes": { "$binary": { "base64": "AQID/w==", "subType": "00" } },
        "regex": { "$regularExpression": { "pattern": "^a/b", "options": "im" } },
        "shell": { "$regex": "x+", "$options": "" },
        "symbol": { "$symbol": "s" },
        "code": { "$code": "return 1" },
        "stamp": { "$timestamp": { "t": 1700000000, "i": 2 } },
        "min": { "$minKey": 1 },
        "max": { "$maxKey": 1 },
        "gone": { "$undefined": true },
        "deep": [{ "ref": { "$ref": "users", "$id": { "$oid": "000000000000000000000001" } } }]
    }"#;
    let expected = json!({
        "_id": "65a1b2c3d4e5f60718293a4b",
        "iso": "2024-03-01T09:00:00.500Z",
        "old": "2024-03-01T09:00:00.000Z",
        "millis": "2024-03-01T09:00:00.500Z",
        "canonical": "1969-12-31T23:59:59.000Z",
        "int": -7,
        "long": 9007199254740993_i64,
        "double": 1.0,
        "nan": "NaN",
        "infinite": "-Infinity",
        "decimal": "1.10000000000000000000000000000000001",
        "uuid": "00112233-4455-6677-8899-aabbccddeeff",
        "legacy_uuid": "00112233-4455-6677-8899-aabbccddeeff",
        "spelled": "00112233-4455-6677-8899-aabbccddeeff",
        "bytes": "010203ff",
        "regex": "/^a/b/im",
        "shell": "/x+/",
        "symbol": "s",
        "code": "return 1",
        "stamp": { "t": 1700000000, "i": 2 },
        "min": "MinKey",
        "max": "MaxKey",
        "gone": null,
        "deep": [{ "ref": { "$ref": "users", "$id": "000000000000000000000001" } }]
    });
    assert_eq!(read("extended.json", text).unwrap(), [expected]);
}

#[test]
fn objects_of_the_user_stay() {
    let document = json!({
        "a": { "$oid": "not an id" },
        "b": { "$date": "yesterday" },
        "c": { "$numberLong": 5 },
        "d": { "$oid": "65a1b2c3d4e5f60718293a4b", "more": 1 },
        "e": { "$regex": "x" },
        "f": { "$set": { "n": 1 } },
        "g": { "$code": "x", "$scope": {} },
        "h": { "$binary": { "base64": "!!!!", "subType": "00" } },
        "i": { "$timestamp": { "t": 1 } },
        "j": { "$numberDouble": "much" },
        "k": { "$undefined": false },
        "l": { "$minKey": 2 }
    });
    assert_eq!(read("own.json", &document.to_string()).unwrap(), [document]);
    // The document itself is a row, not a value
    assert_eq!(read("row.json", r#"{"$numberInt":"1"}"#).unwrap(), [json!({ "$numberInt": "1" })]);
}

#[test]
fn no_digit_is_lost() {
    let kept = |number: &str| {
        let document = read("number.json", &format!("{{\"n\":{number},\"deep\":[{{\"n\": {number} }}]}}")).unwrap().remove(0);
        assert_eq!(document["n"], document["deep"][0]["n"]);
        document["n"].clone()
    };
    // These are numbers, to the last digit
    for number in [
        "0",
        "-1",
        "9223372036854775807",
        "-9223372036854775808",
        "18446744073709551615",
        "0.1",
        "0.30000000000000004",
        "0.10000000000000001",
        "100000000000000000000.0",
        "1.7976931348623157e308",
        "5e-324",
        "-122.41941550000001",
    ] {
        let value = kept(number);
        assert!(value.is_number(), "{number} became {value}");
        if number.contains(['.', 'e']) {
            assert_eq!(value.as_f64().unwrap(), number.parse::<f64>().unwrap(), "{number}");
        } else {
            assert_eq!(value.to_string(), number);
        }
    }
    // These would not survive, they stay as written
    for number in [
        "18446744073709551616",
        "-9223372036854775809",
        "123456789012345678901234567890",
        "12345678901234567.89",
        "12345678901234.567",
        "0.1000000000000000000001",
        "1e400",
        "1e-400",
    ] {
        assert_eq!(kept(number), json!(number));
    }
    // Digits in a text are nobody's business
    assert_eq!(
        read("text.json", r#"{"n":"123456789012345678901234567890"}"#).unwrap(),
        [json!({ "n": "123456789012345678901234567890" })]
    );
    // What is not a number is still refused, however long
    for number in ["0123456789012345678901", "1.2.3456789012345678", "--12345678901234567890", "1e"] {
        assert!(error("bad.json", &format!("{{\"n\":{number}}}")).contains("document 1"), "{number}");
    }
}

#[test]
fn errors_name_the_place() {
    let cut = error("cut.ndjson", "{\"a\":1}\n{\"a\":\"x");
    assert!(cut.contains("document 2") && cut.contains("line 2, byte 8") && cut.contains("cut short"), "{cut}");
    let open = error("open.json", "[{\"a\":1},\n{\"a\":2}\n");
    assert!(open.contains("not closed") || open.contains("before the array is closed"), "{open}");
    assert!(error("comma.json", "[{\"a\":1},").contains("cut short"));
    assert!(error("inside.json", "[{\"a\":1},{\"a\":").contains("document 2"));
    let value = error("value.json", "[{\"a\":1},\n5]");
    assert!(value.contains("line 2, byte 10") && value.contains("document 2 has to be an object"), "{value}");
    assert!(error("string.json", "\"a\"").contains("has to be an object"));
    assert!(error("nested.json", "[[{\"a\":1}]]").contains("has to be an object"));
    assert!(error("between.ndjson", "{\"a\":1},\n{\"a\":2}").contains("has to be an object"));
    assert!(error("trailing.json", "[{\"a\":1},]").contains("has to be an object"));
    assert!(error("missing.json", "[{\"a\":1}{\"a\":2}]").contains("expected \",\""));
    assert!(error("after.json", "[{\"a\":1}] x").contains("after the end of the array"));
    let syntax = error("syntax.ndjson", "{\"a\":1}\n{\"a\" 2}\n");
    assert!(syntax.contains("document 2 (line 2, byte 8)") && syntax.contains("expected `:`"), "{syntax}");
    let quote = error("quote.ndjson", "{\"a\":1}\n{\"a\":\"x}\n{\"a\":3}\n");
    assert!(quote.contains("line 2") && quote.contains("quote"), "{quote}");
    let large = format!("{{\"a\":1}}\n{{\"a\":\"{}\"}}\n", "x".repeat(1 << 20));
    let large = format!("{:#}", read_within("large.ndjson", large.as_bytes(), 1 << 20).unwrap_err());
    assert!(large.contains("document 2") && large.contains("larger than 1 MB"), "{large}");

    let whole = Temporary::new("whole.json.gz", LINES.repeat(1000).as_bytes());
    let packed = std::fs::read(&whole.0).unwrap();
    std::fs::write(&whole.0, &packed[..packed.len() / 2]).unwrap();
    assert!(Json::open(&whole.0, &Options::new(), LIMIT).and_then(|mut json| all_of(&mut json)).is_err());
}

#[test]
fn what_comes_before_an_error_is_read() {
    // Several batches, the damaged document is in the last
    let mut text = String::new();
    for number in 0..100_000 {
        text.push_str(&format!("{{\"n\":{number},\"filler\":\"{}\"}}\n", "z".repeat(100)));
    }
    for (name, tail, expected) in [
        ("late-syntax.ndjson", "{\"n\" 1}\n", "document 100001 (line 100001"),
        ("late-cut.ndjson", "{\"n\":", "cut short"),
    ] {
        let file = Temporary::new(name, format!("{text}{tail}").as_bytes());
        let mut documents = Json::open(&file.0, &Options::new(), LIMIT).unwrap();
        for number in 0..100_000 {
            assert_eq!(documents.next_document().unwrap().unwrap()["n"], number);
        }
        let error = documents.next_document().unwrap_err().to_string();
        assert!(error.contains(expected), "{error}");
    }
}

/// Gives a few bytes at a time, so that a value is cut at every place
struct Trickle {
    text: Cursor<Vec<u8>>,
    most: usize,
}

impl Read for Trickle {
    fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
        let most = self.most.min(buffer.len());
        self.text.read(&mut buffer[..most])
    }
}

#[test]
fn values_cut_anywhere() {
    let text = "[\n {\"a\": 123456789012345678901234567890, \"b\": \"q\\\"\\\\\\n Петров 0123456789abcdef\", \"c\": -1.5e-3},\n {\"a\": {\"$numberInt\": \"5\"}}\n]\n";
    for most in 1..24 {
        // Past the `[`, as `Json::open` leaves it
        let reading = || {
            let trickle = Trickle {
                text: Cursor::new(text.as_bytes().to_vec()),
                most,
            };
            let mut reading = Reading::new(Scanner::new(Box::new(trickle)), None, LIMIT);
            reading.state = State::Array { first: true };
            reading.scanner.peek().unwrap();
            reading.scanner.take(1);
            reading
        };
        assert_eq!(
            all_of(&mut Json::of(reading(), Default::default())).unwrap(),
            [
                json!({ "a": "123456789012345678901234567890", "b": "q\"\\\n Петров 0123456789abcdef", "c": -0.0015 }),
                json!({ "a": 5 })
            ],
            "{most} bytes at a time"
        );
        let mut passing = reading();
        assert!(passing.skip().unwrap() && passing.skip().unwrap() && !passing.skip().unwrap());
        assert_eq!(passing.scanner.line(), 5, "{most} bytes at a time");
    }
}

#[test]
fn documents_over_the_size_of_a_chunk_and_passing_over() {
    let mut text = String::from("[");
    for number in 0..3000 {
        let filler = "y".repeat(if number == 1500 { 5 << 20 } else { number });
        text.push_str(&format!("{{\"n\":{number},\"filler\":\"{filler}\"}},\n"));
    }
    text.push_str("{\"n\":3000}]");
    let file = Temporary::new("chunks.json", text.as_bytes());

    let mut documents = Json::open(&file.0, &Options::new(), LIMIT).unwrap();
    let all = all_of(&mut documents).unwrap();
    assert_eq!(all.len(), 3001);
    assert!(all.iter().enumerate().all(|(number, document)| document["n"] == number));
    assert_eq!(all[1500]["filler"].as_str().unwrap().len(), 5 << 20);
    assert_eq!(documents.bytes_read(), text.len() as u64);

    let mut documents = Json::open(&file.0, &Options::new(), LIMIT).unwrap();
    for _ in 0..2999 {
        assert!(documents.skip_document().unwrap());
    }
    assert_eq!(documents.next_document().unwrap().unwrap()["n"], 2999);
    assert!(documents.skip_document().unwrap());
    assert!(!documents.skip_document().unwrap());
}

fn wrapped(name: &str, content: &str, limit: usize) -> (Option<String>, Vec<Value>) {
    let file = Temporary::new(name, content.as_bytes());
    let mut documents = Json::open(&file.0, &Options::new(), limit).unwrap();
    let wrapper = documents.options().get("wrapper").and_then(Value::as_str).map(str::to_string);
    (wrapper, all_of(&mut documents).unwrap())
}

#[test]
fn wrappers() {
    let rows = [json!({ "n": 1 }), json!({ "n": 2 })];
    for content in [
        r#"{"data":[{"n":1},{"n":2}]}"#,
        r#"{"users":[{"n":1},{"n":2}]}"#,
        "{\n \"total\": 2,\n \"meta\": {\"page\": 1},\n \"data\": [\n  {\"n\": 1},\n  {\"n\": 2}\n ],\n \"next\": null\n}\n",
        r#"{"columns":[{"name":"n"}],"data":[{"n":1},{"n":2}],"log":[{"at":1}]}"#,
    ] {
        assert_eq!(wrapped("wrapper.json", content, LIMIT).1, rows, "{content}");
    }
    assert_eq!(wrapped("none.json", r#"{"data":[]}"#, LIMIT).1, Vec::<Value>::new());

    // One document, or many: not a wrapper
    for content in [
        r#"{"_id":1,"items":[{"n":1}]}"#,
        r#"{"name":"x","orders":[{"n":1}]}"#,
        "{\"data\":[{\"n\":1}]}\n{\"data\":[{\"n\":2}]}\n",
        r#"{"data":[1,2]}"#,
        r#"{"data":{"rows":[{"n":1}]}}"#,
    ] {
        let (wrapper, documents) = wrapped("document.json", content, LIMIT);
        assert_eq!(wrapper, None, "{content}");
        assert!(!documents.is_empty() && documents[0].as_object().is_some(), "{content}");
    }

    // Too large to be one document, whatever the key is called
    let items = (0..40_000).map(|number| format!("{{\"n\":{number}}}")).collect::<Vec<_>>().join(",");
    let (wrapper, documents) = wrapped("large.json", &format!("{{\"ok\":true,\"users\":[{items}],\"total\":40000}}"), 1 << 18);
    assert_eq!((wrapper.as_deref(), documents.len()), (Some("users"), 40_000));
    // Within the limit, but far too large for one row
    let (wrapper, documents) = wrapped("middle.json", &format!("{{\"ok\":true,\"users\":[{items}]}}"), 16 << 20);
    assert_eq!((wrapper.as_deref(), documents.len()), (Some("users"), 40_000));

    let failed = |content: String| format!("{:#}", read_within("failed.json", content.as_bytes(), 1 << 18).unwrap_err());
    // The rows of "users" would be lost
    assert!(failed(format!("{{\"users\":[{{\"n\":1}}],\"orders\":[{items}]}}")).contains("several arrays"));
    assert!(failed(format!("{{\"orders\":[{items}],\"users\":[{{\"n\":1}}]}}")).contains("several arrays"));
    assert!(failed(format!("{{\"data\":{{\"rows\":[{items}]}}}}")).contains("not a wrapper"));
    assert!(failed(format!("{{\"users\":[{items}]")).contains("expected \",\""));
    assert!(failed(format!("{{\"users\":[{items}")).contains("cut short"));
    assert!(failed(format!("{{\"users\":[{items}]}}{{}}")).contains("after the end of the object"));
}

#[test]
fn the_plan_keeps_the_wrapper_and_the_types() {
    let content = r#"{"rows":[{"_id":{"$oid":"65a1b2c3d4e5f60718293a4b"},"at":{"$date":0},"price":{"$numberDecimal":"1.50"},"n":1}],"count":1}"#;
    let file = Temporary::new("plan.json", content.as_bytes());
    let table = survey(&file.0, &Options::new(), 10).unwrap().remove(0);
    assert_eq!(table.options["wrapper"], "rows");
    assert_eq!(table.headers, ["_id", "at", "price", "n"]);
    let kinds: Vec<&str> = table.declared.iter().flatten().map(|declared| declared.kind.as_str()).collect();
    assert_eq!(kinds, ["string", "iso8601", "string", "int64"]);

    let mut source = open(&file.0, &table.options).unwrap();
    let mut record = Vec::new();
    assert!(source.next_record(&mut record).unwrap());
    assert_eq!(record[1].as_deref(), Some("1970-01-01T00:00:00.000Z"));
    assert!(!source.next_record(&mut record).unwrap());

    let options = Options::from_iter([("wrapper".to_string(), json!("data"))]);
    assert!(open(&file.0, &options).err().unwrap().to_string().contains("no array \"data\""));
}
