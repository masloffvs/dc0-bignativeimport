use super::*;
use crate::client::Client;
use crate::detect::{self, Settings};
use crate::import::{self, Destination};
use crate::plan::{ColumnType, Plan};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// A folder of its own, removed with the value
struct Temp(PathBuf);

impl Temp {
    fn new(name: &str) -> Self {
        let path = std::env::temp_dir().join(format!("bni-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).unwrap();
        Self(path)
    }

    fn file(&self, relative: &str, content: &str) {
        let path = self.0.join(relative);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, content).unwrap();
    }
}

impl Drop for Temp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn documents(name: &str) -> Temp {
    let temp = Temp::new(name);
    temp.file("scans/ПТС Петров/10.jpg", "ten");
    temp.file("scans/ПТС Петров/2.jpg", "two");
    temp.file("scans/2024/Паспорт Сидорова/скан 1.pdf", "pdf");
    temp.file("scans/ПТС Петров/Thumbs.db", "x");
    temp.file("scans/ПТС Петров/.DS_Store", "x");
    temp.file("scans/опись.txt", "list");
    temp
}

fn records(path: &Path, options: &Options) -> (Vec<String>, Vec<Vec<Option<String>>>) {
    let mut source = open(path, options).unwrap();
    let mut result = Vec::new();
    let mut record = Vec::new();
    while source.next_record(&mut record).unwrap() {
        result.push(record.clone());
    }
    assert_eq!(source.size(), Some(source.bytes_read()));
    (source.headers().to_vec(), result)
}

fn text(record: &[Option<String>]) -> Vec<&str> {
    record.iter().map(|value| value.as_deref().unwrap_or("-")).collect()
}

#[test]
fn a_record_for_every_file() {
    let temp = documents("files");
    let (headers, records) = records(&temp.0.join("scans"), &Options::new());
    assert_eq!(headers, ["folder", "path", "name", "number", "size", "file"]);
    let found: Vec<Vec<&str>> = records.iter().map(|record| text(record)).collect();
    assert_eq!(
        found,
        [
            ["-", "-", "опись.txt", "1", "4", "опись.txt"],
            ["Паспорт Сидорова", "2024/Паспорт Сидорова", "скан 1.pdf", "1", "3", "2024/Паспорт Сидорова/скан 1.pdf"],
            // 2 before 10, the files of the system are left out
            ["ПТС Петров", "ПТС Петров", "2.jpg", "1", "3", "ПТС Петров/2.jpg"],
            ["ПТС Петров", "ПТС Петров", "10.jpg", "2", "3", "ПТС Петров/10.jpg"],
        ]
    );
    assert_eq!(scan(&temp.0.join("scans")).unwrap().skipped, 2);
}

#[test]
fn a_record_for_every_folder() {
    let temp = documents("folders");
    let mut options = Options::new();
    options.insert("per".into(), json!("folder"));
    let (headers, found) = records(&temp.0.join("scans"), &options);
    assert_eq!(headers, ["folder", "path", "count", "file_1", "file_2"]);
    assert_eq!(text(&found[2]), ["ПТС Петров", "ПТС Петров", "2", "ПТС Петров/2.jpg", "ПТС Петров/10.jpg"]);
    assert_eq!(text(&found[1])[3..], ["2024/Паспорт Сидорова/скан 1.pdf", "-"]);

    // A plan with one column for files: the folder with two must not lose one in silence
    options.insert("files".into(), json!(1));
    let (headers, found) = records(&temp.0.join("scans"), &options);
    assert_eq!(headers.len(), 4);
    assert_eq!(found[2].len(), 5);
}

#[test]
fn numbers_are_ordered_as_numbers() {
    let mut names = vec!["b", "a10", "A2", "a02b", "a2a"];
    names.sort_by(|a, b| natural(a, b));
    assert_eq!(names, ["A2", "a2a", "a02b", "a10", "b"]);
}

#[test]
fn a_row_is_known_by_what_it_is() {
    let record = |values: &[&str]| values.iter().map(|value| Some(value.to_string())).collect::<Vec<_>>();
    let one = record(&["f", "f", "1.jpg", "1", "3", "f/1.jpg"]);
    // The number of the file changes when another one is added before it, its `_id` must not
    let moved = record(&["f", "f", "1.jpg", "2", "3", "f/1.jpg"]);
    let other = record(&["f", "f", "1.jpg", "1", "4", "f/1.jpg"]);
    let options = Options::new();
    let of = |root: &str, record: &[Option<String>]| identity(Path::new(root), &options, record);
    assert_eq!(of("a/scans", &one), of("b/scans", &moved));
    assert_ne!(of("a/scans", &one), of("a/scans", &other));
    assert_ne!(of("a/scans", &one), of("a/more", &one));
}

fn settings() -> Settings {
    Settings {
        driver: None,
        options: Options::new(),
        project: None,
        table: None,
        from: None,
        region: None,
        timezone: "+00:00".into(),
        sample: 100,
    }
}

fn plan_of(path: &Path) -> Plan {
    detect::detect(path, &settings()).unwrap().remove(0).plan
}

#[test]
fn the_plan_of_a_folder() {
    let temp = documents("plan");
    let plan = plan_of(&temp.0.join("scans"));
    assert_eq!(plan.source.driver, "folder");
    assert_eq!(plan.target.table, "scans");
    let columns: Vec<(&str, ColumnType, bool)> = plan.columns.iter().map(|column| (column.name.as_str(), column.kind, column.required)).collect();
    assert_eq!(columns[5], ("file", ColumnType::File, true));
    assert_eq!(columns[3], ("number", ColumnType::Integer, false));
    assert_eq!(plan.manifest()["tables"][0]["columns"][5], json!({ "name": "file", "type": "file", "required": true }));

    // A value that did not come from the scan must not name a file to upload
    let mut wrong = plan.clone();
    wrong.columns[2].kind = ColumnType::File;
    assert!(wrong.validate().is_err());
    let mut wrong = plan;
    wrong.source.driver = "csv".into();
    assert!(wrong.validate().is_err());
}

/// The names of the uploaded files and the rows
type Taken = Arc<Mutex<(Vec<String>, Vec<Value>)>>;

/// Takes uploads and rows as dc0 does, and remembers them
fn server() -> (String, Taken) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = format!("http://{}", listener.local_addr().unwrap());
    let taken = Arc::new(Mutex::new((Vec::new(), Vec::new())));
    let kept = taken.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let kept = kept.clone();
            std::thread::spawn(move || {
                let mut reader = BufReader::new(stream.unwrap());
                loop {
                    let mut head = String::new();
                    loop {
                        let mut line = String::new();
                        if reader.read_line(&mut line).unwrap_or(0) == 0 {
                            return;
                        }
                        if line == "\r\n" {
                            break;
                        }
                        head.push_str(&line);
                    }
                    let header = |name: &str| {
                        head.lines()
                            .filter_map(|line| line.split_once(": "))
                            .find(|(key, _)| key.eq_ignore_ascii_case(name))
                            .map(|(_, value)| value.to_string())
                    };
                    let mut body = vec![0; header("content-length").unwrap().parse().unwrap()];
                    reader.read_exact(&mut body).unwrap();
                    let (status, answer) = if head.starts_with("POST /api/files") {
                        let mut kept = kept.lock().unwrap();
                        kept.0.push(header("x-file-name").unwrap());
                        ("201 Created", json!({ "file": format!("main/p/{}", kept.0.len()), "size": body.len() }))
                    } else {
                        let rows: Vec<Value> = serde_json::from_slice(&body).unwrap();
                        kept.lock().unwrap().1.extend(rows);
                        ("202 Accepted", json!({}))
                    };
                    let answer = answer.to_string();
                    let reply = format!("HTTP/1.1 {status}\r\nContent-Length: {}\r\n\r\n{answer}", answer.len());
                    if reader.get_mut().write_all(reply.as_bytes()).is_err() {
                        return;
                    }
                }
            });
        }
    });
    (address, taken)
}

fn run(plan: &Plan, temp: &Temp, address: &str, restart: bool) -> import::Summary {
    let settings = import::Settings {
        destination: Destination::Server {
            client: Client::new(address).unwrap(),
            key: "dc0_test".into(),
            actor: "test".into(),
        },
        batch_size: 100,
        jobs: 2,
        patience: Duration::from_secs(5),
        rejects: temp.0.join("rejects.csv"),
        state: Some(temp.0.join("state.json")),
        journal: Some(temp.0.join("files.ndjson")),
        restart,
        skip_completed: false,
        quiet: true,
    };
    import::run(plan, Path::new(&plan.source.path), &settings).unwrap()
}

#[test]
fn only_what_is_new_is_sent_again() {
    let temp = documents("import");
    temp.file("scans/ПТС Петров/empty.jpg", "");
    let plan = plan_of(&temp.0.join("scans"));
    let (address, taken) = server();

    let first = run(&plan, &temp, &address, false);
    assert_eq!((first.imported, first.uploaded, first.rejected, first.unchanged), (4, 4, 1, 0));
    {
        let taken = taken.lock().unwrap();
        assert!(taken.0.contains(&"%D1%81%D0%BA%D0%B0%D0%BD%201.pdf".to_string()));
        // The row holds what the upload has answered
        assert!(taken.1.iter().all(|row| row["file"].as_str().unwrap().starts_with("main/p/")));
    }
    let ids: Vec<Value> = taken.lock().unwrap().1.iter().map(|row| row["_id"].clone()).collect();

    // A folder is added: only its file goes
    temp.file("scans/ВУ Иванов/1.png", "new");
    let second = run(&plan, &temp, &address, false);
    assert_eq!((second.imported, second.uploaded, second.unchanged), (1, 1, 4));

    // Every row again: the files are not uploaded twice, and the rows keep their `_id`
    let third = run(&plan, &temp, &address, true);
    assert_eq!((third.imported, third.uploaded, third.unchanged), (5, 0, 0));
    let taken = taken.lock().unwrap();
    assert_eq!(taken.0.len(), 5);
    assert!(ids.iter().all(|id| taken.1[5..].iter().any(|row| &row["_id"] == id)));
}
