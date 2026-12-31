//! The pipeline: one thread reads the file, several clean and send batches, one records what is done, in file order.
//! Memory does not grow with the file. The position reached is saved after every batch, so an import can be stopped at
//! any moment and started again.

use crate::client::{Client, Sent};
use crate::convert::Converter;
use crate::driver::{self, RecordSource};
use crate::plan::{Plan, write_json};
use anyhow::{Context, Result, anyhow, bail};
use indicatif::{ProgressBar, ProgressStyle};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, SyncSender, sync_channel};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// The gateway takes requests of up to 10 MB
const MAX_REQUEST_BYTES: usize = 8 * 1024 * 1024;
const MAX_REQUEST_ROWS: usize = 10_000;
const ATTEMPTS: u32 = 10;
/// Requests of one batch refused one after another before we give up: the table differs from the plan
const MAX_REFUSALS: u32 = 50;

pub enum Destination {
    Server {
        client: Client,
        key: String,
        actor: String,
    },
    /// Nothing is sent; the rows are written to a file if there is one
    DryRun(Option<PathBuf>),
}

pub struct Settings {
    pub destination: Destination,
    pub batch_size: usize,
    pub jobs: usize,
    pub rejects: PathBuf,
    /// Where the position is kept; none for a dry run
    pub state: Option<PathBuf>,
    pub restart: bool,
    /// Leave a finished import be instead of failing, for a run of several plans
    pub skip_completed: bool,
    pub quiet: bool,
}

#[derive(Debug, Default)]
pub struct Summary {
    /// Records that earlier runs had already taken care of
    pub skipped: u64,
    pub imported: u64,
    pub rejected: u64,
    /// Nothing was done: an earlier run had finished
    pub completed_before: bool,
    /// Column name and how many of its values were dropped or left as they were
    pub warnings: Vec<(String, u64)>,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct State {
    file: String,
    plan: String,
    next_record: u64,
    imported: u64,
    rejected: u64,
    completed: bool,
}

/// Size, start and end of the file: enough to notice that it is another one, without reading gigabytes twice
pub fn fingerprint(path: &Path) -> Result<String> {
    const PIECE: u64 = 1024 * 1024;
    let mut file = File::open(path).with_context(|| format!("cannot open {}", path.display()))?;
    let size = file.metadata()?.len();
    let mut hash = Sha256::new_with_prefix(size.to_le_bytes());
    for start in [0, size.saturating_sub(PIECE)] {
        file.seek(SeekFrom::Start(start))?;
        std::io::copy(&mut (&mut file).take(PIECE), &mut hash)?;
    }
    Ok(hex(&hash.finalize()))
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

struct Job {
    index: u64,
    /// Number of the first record in the file, from 0
    first: u64,
    records: Vec<Vec<Option<String>>>,
    bytes_read: u64,
}

struct Reject {
    number: u64,
    reason: String,
    record: Vec<Option<String>>,
}

struct Done {
    index: u64,
    end: u64,
    bytes_read: u64,
    imported: u64,
    rejects: Vec<Reject>,
    warnings: Vec<u64>,
}

pub fn run(plan: &Plan, path: &Path, settings: &Settings) -> Result<Summary> {
    let driver = driver::by_name(&plan.source.driver)?;
    let mut source = (driver.open)(path, &plan.source.options)?;
    let headers = source.headers().to_vec();
    let fingerprint = fingerprint(path)?;
    let converter = Converter::new(plan, &headers, &fingerprint)?;
    let plan_hash = hex(&Sha256::digest(serde_json::to_vec(plan)?));

    let previous = match &settings.state {
        Some(file) if file.exists() && !settings.restart => {
            let state: State = serde_json::from_slice(&std::fs::read(file)?).with_context(|| format!("{} is damaged, use --restart", file.display()))?;
            if state.file != fingerprint || state.plan != plan_hash {
                bail!("the file or the plan changed since the interrupted import; run with --restart to start over");
            }
            if state.completed && settings.skip_completed {
                return Ok(Summary {
                    completed_before: true,
                    ..Default::default()
                });
            }
            if state.completed {
                bail!("this file is already imported ({} rows); run with --restart to send it again", state.imported);
            }
            Some(state)
        }
        _ => None,
    };
    let start = previous.as_ref().map_or(0, |state| state.next_record);
    let mut state = previous.unwrap_or(State {
        file: fingerprint,
        plan: plan_hash,
        next_record: 0,
        imported: 0,
        rejected: 0,
        completed: false,
    });
    let mut summary = Summary {
        skipped: start,
        ..Default::default()
    };

    let mut rejects = Rejects::new(&settings.rejects, &headers, start > 0)?;
    let mut preview = match &settings.destination {
        Destination::DryRun(Some(file)) => Some(Mutex::new(File::create(file)?)),
        _ => None,
    };

    let progress = if settings.quiet {
        ProgressBar::hidden()
    } else {
        ProgressBar::new(std::fs::metadata(path)?.len())
    };
    progress.set_style(ProgressStyle::with_template("{bar:30} {percent:>3}%  {msg}  {elapsed}")?);

    let jobs = settings.jobs.clamp(1, 32);
    let batch_size = settings.batch_size.clamp(1, MAX_REQUEST_ROWS);
    let (job_sender, job_receiver) = sync_channel::<Job>(jobs);
    let (done_sender, done_receiver) = sync_channel::<Result<Done>>(jobs);
    let job_receiver = Arc::new(Mutex::new(job_receiver));
    let stop = AtomicBool::new(false);
    let mut warnings = vec![0u64; converter.warning_columns().len()];

    let outcome: Result<()> = std::thread::scope(|scope| {
        let reader = scope.spawn(|| read(source.as_mut(), start, batch_size, job_sender, &stop));
        for _ in 0..jobs {
            let receiver = job_receiver.clone();
            let sender = done_sender.clone();
            let (converter, preview, stop, progress) = (&converter, preview.as_ref(), &stop, &progress);
            scope.spawn(move || work(plan, converter, settings, preview, &receiver, sender, stop, progress));
        }
        drop(done_sender);
        drop(job_receiver);

        let mut failure = None;
        let mut waiting = BTreeMap::new();
        let mut next = 0;
        for done in done_receiver {
            let done = match done {
                Ok(done) => done,
                Err(error) => {
                    stop.store(true, Ordering::Relaxed);
                    failure.get_or_insert(error);
                    continue;
                }
            };
            waiting.insert(done.index, done);
            // In file order, so that the saved position never jumps over a batch that is still on its way
            while let Some(done) = waiting.remove(&next) {
                next += 1;
                for reject in &done.rejects {
                    rejects.add(reject)?;
                }
                rejects.flush()?;
                for (total, count) in warnings.iter_mut().zip(&done.warnings) {
                    *total += count;
                }
                summary.imported += done.imported;
                summary.rejected += done.rejects.len() as u64;
                state.next_record = done.end;
                state.imported += done.imported;
                state.rejected += done.rejects.len() as u64;
                if let Some(file) = &settings.state {
                    write_json(file, &serde_json::to_value(&state)?)?;
                }
                progress.set_position(done.bytes_read);
                progress.set_message(format!("{} rows, {} rejected", state.imported, state.rejected));
            }
        }
        let read = reader.join().map_err(|_| anyhow!("the reader thread crashed"))?;
        match failure {
            Some(error) => Err(error),
            None => read,
        }
    });
    progress.finish_and_clear();
    if let Some(preview) = preview.as_mut() {
        preview.get_mut().map_err(|_| anyhow!("a worker crashed"))?.flush()?;
    }
    outcome.with_context(|| format!("stopped after {} imported rows; run the same command to continue", state.imported))?;

    state.completed = true;
    if let Some(file) = &settings.state {
        write_json(file, &serde_json::to_value(&state)?)?;
    }
    summary.warnings = converter
        .warning_columns()
        .into_iter()
        .zip(warnings)
        .filter(|(_, count)| *count > 0)
        .map(|(name, count)| (name.to_string(), count))
        .collect();
    Ok(summary)
}

fn read(source: &mut dyn RecordSource, start: u64, batch_size: usize, jobs: SyncSender<Job>, stop: &AtomicBool) -> Result<()> {
    let mut record = Vec::new();
    let mut records = Vec::with_capacity(batch_size);
    let mut bytes = 0;
    let (mut number, mut first, mut index) = (0u64, start, 0u64);
    loop {
        let more = !stop.load(Ordering::Relaxed) && source.next_record(&mut record).with_context(|| format!("cannot read record {}", number + 1))?;
        if more {
            number += 1;
            if number <= start {
                continue;
            }
            bytes += record.iter().flatten().map(String::len).sum::<usize>();
            records.push(std::mem::take(&mut record));
        }
        // Long rows make a batch smaller: what waits in memory is bounded by bytes too
        if records.len() >= batch_size || bytes >= MAX_REQUEST_BYTES || (!more && !records.is_empty()) {
            let count = records.len() as u64;
            let job = Job {
                index,
                first,
                records: std::mem::take(&mut records),
                bytes_read: source.bytes_read(),
            };
            // The workers are gone after a fatal error
            if jobs.send(job).is_err() {
                return Ok(());
            }
            index += 1;
            first += count;
            bytes = 0;
        }
        if !more {
            return Ok(());
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn work(
    plan: &Plan,
    converter: &Converter,
    settings: &Settings,
    preview: Option<&Mutex<File>>,
    jobs: &Mutex<Receiver<Job>>,
    done: SyncSender<Result<Done>>,
    stop: &AtomicBool,
    progress: &ProgressBar,
) {
    loop {
        let Ok(job) = jobs.lock().map(|receiver| receiver.recv()) else { return };
        let Ok(job) = job else { return };
        // Keep draining, so that the reader is not left blocked
        if stop.load(Ordering::Relaxed) {
            continue;
        }
        let result = process(plan, converter, settings, preview, job, stop, progress);
        let failed = result.is_err();
        if failed {
            stop.store(true, Ordering::Relaxed);
        }
        if done.send(result).is_err() {
            return;
        }
    }
}

fn process(plan: &Plan, converter: &Converter, settings: &Settings, preview: Option<&Mutex<File>>, job: Job, stop: &AtomicBool, progress: &ProgressBar) -> Result<Done> {
    let mut rows: Vec<(u64, String)> = Vec::with_capacity(job.records.len());
    let mut rejects = Vec::new();
    let mut warnings = vec![0u64; converter.warning_columns().len()];
    for (offset, record) in job.records.iter().enumerate() {
        let number = job.first + offset as u64;
        match converter.convert(number, record) {
            Ok(row) => {
                let text = serde_json::to_string(&row.values)?;
                if text.len() + 2 > MAX_REQUEST_BYTES {
                    rejects.push(Reject {
                        number,
                        reason: "the row is larger than 8 MB".into(),
                        record: record.clone(),
                    });
                    continue;
                }
                for column in row.warnings {
                    warnings[column] += 1;
                }
                rows.push((number, text));
            }
            Err(reason) => rejects.push(Reject {
                number,
                reason,
                record: record.clone(),
            }),
        }
    }

    let mut imported = 0;
    match &settings.destination {
        Destination::DryRun(_) => {
            imported = rows.len() as u64;
            if let Some(file) = preview {
                let mut file = file.lock().map_err(|_| anyhow!("a worker crashed"))?;
                for (_, row) in &rows {
                    writeln!(file, "{row}")?;
                }
            }
        }
        Destination::Server { client, key, actor } => {
            let mut limit = MAX_REQUEST_ROWS;
            let mut attempt = 0;
            let mut refusals = 0;
            while !rows.is_empty() {
                let mut body = String::from("[");
                let mut count = 0;
                for (_, row) in rows.iter().take(limit) {
                    if count > 0 && body.len() + row.len() + 2 > MAX_REQUEST_BYTES {
                        break;
                    }
                    if count > 0 {
                        body.push(',');
                    }
                    body.push_str(row);
                    count += 1;
                }
                body.push(']');
                match client.ingest(&plan.target.table, key, actor, body.as_bytes()) {
                    Sent::Accepted => {
                        imported += count as u64;
                        rows.drain(..count);
                        attempt = 0;
                        refusals = 0;
                    }
                    Sent::Rows(errors) => {
                        refusals += 1;
                        // Every row would fail the same way: the table is not what the plan says
                        if let Some(error) = errors.iter().find(|error| error.message == "is not in the table") {
                            bail!(
                                "the table has no column \"{}\"; apply the schema of this plan first",
                                error.column.as_deref().unwrap_or("?")
                            );
                        }
                        if refusals > MAX_REFUSALS {
                            bail!("the server keeps refusing rows: {}", errors[0].message);
                        }
                        let mut bad: BTreeMap<usize, String> = BTreeMap::new();
                        for error in errors.into_iter().filter(|error| error.row < count) {
                            let reason = match &error.column {
                                Some(column) => format!("{column}: {}", error.message),
                                None => error.message,
                            };
                            bad.entry(error.row).or_insert(reason);
                        }
                        if bad.is_empty() {
                            bail!("the server refused rows without saying which");
                        }
                        // From the end, so that the positions before stay right
                        for (position, reason) in bad.into_iter().rev() {
                            let (number, _) = rows.remove(position);
                            let record = job.records[(number - job.first) as usize].clone();
                            rejects.push(Reject {
                                number,
                                reason: format!("server: {reason}"),
                                record,
                            });
                        }
                    }
                    Sent::TooLarge if count > 1 => limit = count / 2,
                    Sent::TooLarge => bail!("the server does not take even one row: it is too large"),
                    Sent::Later(reason) => {
                        attempt += 1;
                        if attempt >= ATTEMPTS {
                            bail!("gave up after {ATTEMPTS} attempts: {reason}");
                        }
                        progress.suspend(|| eprintln!("retrying ({attempt}/{ATTEMPTS}): {reason}"));
                        for _ in 0..(1u32 << attempt.min(5)).min(30) * 10 {
                            if stop.load(Ordering::Relaxed) {
                                bail!("stopped");
                            }
                            std::thread::sleep(Duration::from_millis(100));
                        }
                    }
                    Sent::Fatal(reason) => bail!("{reason}"),
                }
            }
        }
    }
    rejects.sort_by_key(|reject| reject.number);
    Ok(Done {
        index: job.index,
        end: job.first + job.records.len() as u64,
        bytes_read: job.bytes_read,
        imported,
        rejects,
        warnings,
    })
}

/// A CSV of what was not imported: the number of the record, the reason, then the record as it was
struct Rejects {
    path: PathBuf,
    headers: Vec<String>,
    writer: Option<csv::Writer<File>>,
    resumed: bool,
}

impl Rejects {
    /// A new run removes the rejects of the previous one, a resumed run adds to them
    fn new(path: &Path, headers: &[String], resumed: bool) -> Result<Self> {
        if !resumed && path.exists() {
            std::fs::remove_file(path).with_context(|| format!("cannot remove {}", path.display()))?;
        }
        Ok(Self {
            path: path.to_path_buf(),
            headers: headers.to_vec(),
            writer: None,
            resumed,
        })
    }

    fn add(&mut self, reject: &Reject) -> Result<()> {
        if self.writer.is_none() {
            let fresh = !self.resumed || !self.path.exists();
            let file = OpenOptions::new()
                .create(true)
                .append(true)
                .open(&self.path)
                .with_context(|| format!("cannot write {}", self.path.display()))?;
            let mut writer = csv::WriterBuilder::new().flexible(true).from_writer(file);
            if fresh {
                writer.write_record(["record", "reason"].into_iter().chain(self.headers.iter().map(String::as_str)))?;
            }
            self.writer = Some(writer);
        }
        if let Some(writer) = &mut self.writer {
            let number = (reject.number + 1).to_string();
            writer.write_record(
                [number.as_str(), reject.reason.as_str()]
                    .into_iter()
                    .chain(reject.record.iter().map(|value| value.as_deref().unwrap_or("NULL"))),
            )?;
        }
        Ok(())
    }

    fn flush(&mut self) -> Result<()> {
        if let Some(writer) = &mut self.writer {
            writer.flush()?;
        }
        Ok(())
    }
}
