use anyhow::{Context, Result, bail};
use bignativeimport::client::Client;
use bignativeimport::detect::{self, Detection};
use bignativeimport::driver::Options;
use bignativeimport::import::{self, Destination};
use bignativeimport::plan::{Plan, write_json};
use clap::{Args, Parser, Subcommand};
use serde_json::{Value, json};
use std::io::{IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

/// Imports large local files into dc0: detects the schema, cleans the values, sends the rows. A folder of folders with
/// documents is uploaded file by file.
///
/// The usual way: `plan` a file, look at the plan, `apply` it to dc0, `import` it. A database dump gets a plan for every
/// table; `apply` and `import` take them all at once.
#[derive(Parser)]
#[command(version)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Show what was detected in a file, without writing anything
    Inspect(Detect),
    /// Write the import plan and the dc0 schema file, for a dump one of each per table
    Plan {
        #[command(flatten)]
        detect: Detect,
        /// Where to write the plan of one table [default: <file>.plan.json, <file>.<table>.plan.json for several]
        #[arg(short, long)]
        out: Option<PathBuf>,
        /// Overwrite an existing plan
        #[arg(long)]
        force: bool,
    },
    /// Write the dc0 schema file again, after the plan was edited
    Schema {
        plan: PathBuf,
        /// Where to write it [default: <plan>.schema.json]
        #[arg(short, long)]
        out: Option<PathBuf>,
    },
    /// Create the project, tables and columns of plans in dc0 (asks for your login)
    Apply {
        #[arg(required = true)]
        plans: Vec<PathBuf>,
        /// Address of dc0, such as http://192.168.1.10
        #[arg(long, env = "DC0_SERVER")]
        server: String,
        /// Your name in the dc0 console; the password is asked, or read from DC0_PASSWORD
        #[arg(long, env = "DC0_USER")]
        user: String,
        /// Do not ask for confirmation
        #[arg(short, long)]
        yes: bool,
    },
    /// Clean the rows of a file and send them to dc0
    Import {
        /// Imported one after another; the ones that are done are passed over when the command is run again
        #[arg(required = true)]
        plans: Vec<PathBuf>,
        /// Import this file or folder instead of the one named in the plan
        #[arg(long)]
        file: Option<PathBuf>,
        /// Address of dc0, such as http://192.168.1.10
        #[arg(long, env = "DC0_SERVER", required_unless_present = "dry_run")]
        server: Option<String>,
        /// Project key; better given in the environment than on the command line
        #[arg(long, env = "DC0_KEY", hide_env_values = true, required_unless_present = "dry_run")]
        key: Option<String>,
        /// Recorded as who created the rows
        #[arg(long, default_value = "bignativeimport")]
        actor: String,
        /// Check and clean everything, send nothing
        #[arg(long)]
        dry_run: bool,
        /// With --dry-run: write the cleaned rows here, one JSON object per line
        #[arg(long, requires = "dry_run")]
        preview: Option<PathBuf>,
        /// Rows in one request, up to 10000
        #[arg(long, default_value_t = 5000)]
        batch_size: usize,
        /// Threads that clean rows and send them at the same time, up to 32 [default: one for a core, 4 to 16]
        #[arg(long)]
        jobs: Option<usize>,
        /// Hours to keep trying while the server does not take rows
        #[arg(long, default_value_t = 24)]
        wait_hours: u64,
        /// Forget the progress of an earlier run
        #[arg(long)]
        restart: bool,
        /// No progress bar
        #[arg(short, long)]
        quiet: bool,
    },
}

#[derive(Args)]
struct Detect {
    /// A file, or a folder with documents
    file: PathBuf,
    /// Folder: a row for every "file" or for every "folder" with all its files [default: file]
    #[arg(long, value_parser = ["file", "folder"])]
    per: Option<String>,
    /// How to read the file [default: by its extension]
    #[arg(long)]
    driver: Option<String>,
    /// CSV: one character or "tab" [default: detected]
    #[arg(long)]
    delimiter: Option<String>,
    /// CSV: such as utf-8 or windows-1251 [default: detected]
    #[arg(long)]
    encoding: Option<String>,
    /// CSV: the first line is already data
    #[arg(long, conflicts_with = "header")]
    no_header: bool,
    /// CSV: the first line is a header
    #[arg(long)]
    header: bool,
    /// dc0 project [default: imports]
    #[arg(long)]
    project: Option<String>,
    /// dc0 table [default: from the file name or the table of the dump]
    #[arg(long)]
    table: Option<String>,
    /// Dump: only this table of it, as `name` or `schema.name` [default: all]
    #[arg(long)]
    from_table: Option<String>,
    /// Country of phone numbers without a code, such as RU or US [default: RU for Cyrillic data]
    #[arg(long)]
    region: Option<String>,
    /// Zone of times that have none
    #[arg(long, default_value = "+00:00", allow_hyphen_values = true)]
    timezone: String,
    /// Records looked at to detect the columns
    #[arg(long, default_value_t = 20_000)]
    sample: usize,
}

impl Detect {
    fn run(&self) -> Result<Vec<Detection>> {
        let mut options = Options::new();
        if let Some(delimiter) = &self.delimiter {
            options.insert("delimiter".into(), json!(delimiter));
        }
        if let Some(encoding) = &self.encoding {
            options.insert("encoding".into(), json!(encoding));
        }
        if let Some(per) = &self.per {
            options.insert("per".into(), json!(per));
        }
        if self.header || self.no_header {
            options.insert("header".into(), json!(self.header));
        }
        bignativeimport::filters::parse_offset(&self.timezone)?;
        detect::detect(
            &self.file,
            &detect::Settings {
                driver: self.driver.clone(),
                options,
                project: self.project.clone(),
                table: self.table.clone(),
                from: self.from_table.clone(),
                region: self.region.as_ref().map(|region| region.to_ascii_uppercase()),
                timezone: self.timezone.clone(),
                sample: self.sample,
            },
        )
    }
}

fn main() {
    if let Err(error) = run(Cli::parse().command) {
        eprintln!("error: {error:#}");
        std::process::exit(1);
    }
}

fn run(command: Command) -> Result<()> {
    match command {
        Command::Inspect(detect) => {
            for (number, detection) in detect.run()?.iter().enumerate() {
                if number > 0 {
                    println!();
                }
                describe(detection);
            }
        }
        Command::Plan { detect, out, force } => write_plans(&detect, out, force)?,
        Command::Schema { plan, out } => {
            let out = out.unwrap_or_else(|| schema_path(&plan));
            write_json(&out, &Plan::load(&plan)?.manifest())?;
            println!("Schema: {}", out.display());
        }
        Command::Apply { plans, server, user, yes } => apply(&load(&plans)?, &server, &user, yes)?,
        Command::Import {
            plans,
            file,
            server,
            key,
            actor,
            dry_run,
            preview,
            batch_size,
            jobs,
            wait_hours,
            restart,
            quiet,
        } => {
            let jobs = jobs.unwrap_or_else(|| std::thread::available_parallelism().map_or(4, |cores| cores.get().clamp(4, 16)));
            let several = plans.len() > 1;
            if several && preview.is_some() {
                bail!("--preview takes one plan");
            }
            if actor.is_empty() || actor.len() > 128 || !actor.bytes().all(|byte| byte.is_ascii_graphic()) {
                bail!("--actor takes 1 to 128 visible ASCII characters without spaces");
            }
            for (plan_path, plan) in plans.iter().zip(load(&plans)?) {
                let file = file.clone().unwrap_or_else(|| PathBuf::from(&plan.source.path));
                if !file.exists() {
                    bail!("{} is not there; give the file with --file", file.display());
                }
                let destination = match (dry_run, &server, &key) {
                    (true, ..) => Destination::DryRun(preview.clone()),
                    (false, Some(server), Some(key)) => Destination::Server {
                        client: Client::new(server)?,
                        key: key.clone(),
                        actor: actor.clone(),
                    },
                    _ => bail!("--server and --key are needed"),
                };
                let rejects = sibling(plan_path, if dry_run { "dry-run.rejects.csv" } else { "rejects.csv" });
                let settings = import::Settings {
                    destination,
                    batch_size,
                    jobs,
                    patience: Duration::from_secs(wait_hours.saturating_mul(3600)),
                    rejects: rejects.clone(),
                    state: (!dry_run).then(|| sibling(plan_path, "state.json")),
                    journal: (!dry_run).then(|| sibling(plan_path, "files.ndjson")),
                    restart,
                    skip_completed: several,
                    quiet: quiet || !std::io::stderr().is_terminal(),
                };
                if several {
                    println!("{}:", plan.target.table);
                }
                let summary = import::run(&plan, &file, &settings)?;
                if summary.completed_before {
                    println!("Imported by an earlier run");
                    continue;
                }
                if summary.uploaded > 0 {
                    println!("Uploaded {} file(s)", summary.uploaded);
                }
                if summary.unchanged > 0 {
                    println!("Already there: {} rows", summary.unchanged);
                }
                if summary.skipped > 0 {
                    println!("Continued after {} records of the earlier run", summary.skipped);
                }
                println!("{}: {} rows", if dry_run { "Ready to import" } else { "Imported" }, summary.imported);
                for (column, count) in &summary.warnings {
                    println!("  {column}: {count} value(s) did not pass the filters and were kept or left out");
                }
                if summary.rejected > 0 {
                    println!("Rejected: {} rows, see {}", summary.rejected, rejects.display());
                }
            }
        }
    }
    Ok(())
}

fn load(paths: &[PathBuf]) -> Result<Vec<Plan>> {
    paths.iter().map(|path| Plan::load(path)).collect()
}

fn write_plans(detect: &Detect, out: Option<PathBuf>, force: bool) -> Result<()> {
    let detections = detect.run()?;
    let several = detections.len() > 1;
    if several && out.is_some() {
        bail!("--out names one plan and the dump has {} tables: pick one with --from-table", detections.len());
    }
    let paths: Vec<PathBuf> = detections
        .iter()
        .map(|detection| {
            let suffix = if several {
                format!("{}.plan.json", detection.plan.target.table)
            } else {
                "plan.json".to_string()
            };
            out.clone().unwrap_or_else(|| beside(&detect.file, &suffix))
        })
        .collect();
    // All or nothing: a plan that was edited must not be lost halfway
    if let Some(path) = paths.iter().find(|path| path.exists() && !force) {
        bail!("{} already exists; use --force to overwrite it, or --out", path.display());
    }
    for (number, (detection, path)) in detections.iter().zip(&paths).enumerate() {
        if number > 0 {
            println!();
        }
        describe(detection);
        detection.plan.save(path)?;
        let schema = schema_path(path);
        write_json(&schema, &detection.plan.manifest())?;
        println!("\nPlan:   {}\nSchema: {}", path.display(), schema.display());
    }
    let list: Vec<String> = paths.iter().map(|path| argument(&path.display().to_string())).collect();
    let list = list.join(" ");
    println!("\nCheck the plan{}, then:", if several { "s" } else { "" });
    println!("  apply {list} --server <url> --user <name>");
    println!("  import {list} --server <url>");
    Ok(())
}

/// Quoted if a shell would split it
fn argument(path: &str) -> String {
    if path.contains(' ') { format!("\"{path}\"") } else { path.to_string() }
}

/// `data.csv` -> `data.<suffix>`; a folder `scans` -> `scans.<suffix>` next to it, not inside: a plan is not a document
fn beside(path: &Path, suffix: &str) -> PathBuf {
    if !path.is_dir() {
        return sibling(path, suffix);
    }
    let path = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
    let name = path.file_name().and_then(|value| value.to_str()).unwrap_or("import");
    // The whole name: "scans 2024.03" has no extension
    path.with_file_name(format!("{name}.{suffix}"))
}

/// `data.csv` or `data.plan.json` -> `data.<suffix>` in the same folder
fn sibling(path: &Path, suffix: &str) -> PathBuf {
    let name = path.file_name().and_then(|value| value.to_str()).unwrap_or("import");
    let stem = name
        .strip_suffix(".plan.json")
        .or_else(|| name.strip_suffix(".sql.gz"))
        // `data.csv.gz` is `data`, as `data.csv` is
        .or_else(|| name.strip_suffix(".gz").unwrap_or(name).rsplit_once('.').map(|(stem, _)| stem))
        .unwrap_or(name);
    path.with_file_name(format!("{stem}.{suffix}"))
}

fn schema_path(plan: &Path) -> PathBuf {
    sibling(plan, "schema.json")
}

/// Values of files are shown on one line and cut
fn short(value: &str) -> String {
    let line: String = value.chars().map(|c| if c.is_control() { ' ' } else { c }).collect();
    match line.char_indices().nth(40) {
        Some((at, _)) => format!("{}…", &line[..at]),
        None => line,
    }
}

fn describe(detection: &Detection) {
    let Plan { source, target, columns, .. } = &detection.plan;
    let options = source
        .options
        .iter()
        .map(|(name, value)| format!("{name}={}", value.as_str().map_or_else(|| value.to_string(), str::to_string)))
        .collect::<Vec<_>>();
    println!("{} ({} driver: {})", source.path, source.driver, options.join(", "));
    let rows = detection.rows.map_or_else(String::new, |rows| format!(" of {rows}"));
    println!(
        "Looked at {}{rows} records. Target: project \"{}\", table \"{}\"\n",
        detection.sampled, target.project, target.table
    );
    for (column, examples) in columns.iter().zip(&detection.examples) {
        let kind = serde_json::to_value(column.kind)
            .ok()
            .and_then(|value| value.as_str().map(str::to_string))
            .unwrap_or_default();
        println!("{} <- \"{}\"{}", column.name, short(&column.source), if column.skip { " (skipped)" } else { "" });
        let filters = if column.filters.is_empty() {
            String::new()
        } else {
            format!("; filters: {}", column.filters.join(" "))
        };
        println!("    {kind}, {}{filters}", column.semantic);
        for (before, after) in examples {
            match after {
                Some(after) if after == before => println!("      {}", short(before)),
                Some(after) => println!("      {} -> {}", short(before), short(after)),
                None => println!("      {} -> (does not pass)", short(before)),
            }
        }
    }
    if !detection.notes.is_empty() {
        println!("\nWorth a look:");
        for note in &detection.notes {
            println!("  - {note}");
        }
    }
}

/// The limit of a dc0 schema file
const MANIFEST_TABLES: usize = 50;

/// One schema file for every project of the plans
fn manifests(plans: &[Plan]) -> Vec<Value> {
    let mut projects: Vec<(&str, Vec<Value>)> = Vec::new();
    for plan in plans {
        let project = plan.target.project.trim();
        let table = plan.manifest()["tables"][0].take();
        match projects.iter_mut().find(|(name, tables)| *name == project && tables.len() < MANIFEST_TABLES) {
            Some((_, tables)) => tables.push(table),
            None => projects.push((project, vec![table])),
        }
    }
    projects
        .into_iter()
        .map(|(project, tables)| json!({ "dc0": 1, "project": project, "tables": tables }))
        .collect()
}

fn apply(plans: &[Plan], server: &str, user: &str, yes: bool) -> Result<()> {
    let client = Client::new(server)?;
    if server.starts_with("http://") {
        eprintln!("warning: the address is not https, the password travels in the open");
    }
    let password = match std::env::var("DC0_PASSWORD") {
        Ok(password) => password,
        Err(_) => rpassword::prompt_password(format!("Password of {user}: ")).context("cannot read the password; set DC0_PASSWORD")?,
    };
    let cookie = client.sign_in(user, &password)?;
    let result = apply_signed_in(&manifests(plans), &client, &cookie, yes);
    client.sign_out(&cookie);
    result
}

fn apply_signed_in(manifests: &[Value], client: &Client, cookie: &str, yes: bool) -> Result<()> {
    let mut changed = Vec::new();
    for manifest in manifests {
        if preview(manifest, client, cookie)? > 0 {
            changed.push(manifest);
        }
    }
    if changed.is_empty() {
        println!("  everything is already there");
        return Ok(());
    }
    if !yes {
        print!("Apply? [y/N] ");
        std::io::stdout().flush()?;
        let mut answer = String::new();
        std::io::stdin().read_line(&mut answer)?;
        if !answer.trim().eq_ignore_ascii_case("y") {
            bail!("nothing was changed");
        }
    }
    let mut issued = false;
    for manifest in changed {
        let result = client.setup("/api/setup", cookie, manifest)?;
        if result["problems"].as_array().is_some_and(|list| !list.is_empty()) {
            bail!("the schema changed meanwhile, run apply again");
        }
        if let Some(key) = result["projectKey"].as_str() {
            issued = true;
            let project = manifest["project"].as_str().unwrap_or_default();
            println!("\nKey of the project \"{project}\", shown only now:\n  {key}\nPut it into DC0_KEY for the import.");
        }
    }
    println!("Done.");
    if !issued {
        println!("No new project key was issued, use the one of the project for the import.");
    }
    Ok(())
}

/// Says what applying a schema file would do, returns the number of changes
fn preview(manifest: &Value, client: &Client, cookie: &str) -> Result<usize> {
    let preview = client.setup("/api/setup/preview", cookie, manifest)?;
    let problems = preview["problems"].as_array().cloned().unwrap_or_default();
    if !problems.is_empty() {
        let text: Vec<String> = problems.iter().map(describe_problem).collect();
        bail!("dc0 cannot take this schema as it is, nothing was changed:\n  {}", text.join("\n  "));
    }
    println!("Project \"{}\":", preview["project"].as_str().or_else(|| manifest["project"].as_str()).unwrap_or_default());
    let mut changes = 0;
    for step in preview["steps"].as_array().into_iter().flatten() {
        let columns = step["columns"]
            .as_array()
            .map(|list| list.iter().filter_map(Value::as_str).collect::<Vec<_>>().join(", "))
            .unwrap_or_default();
        let create = step["create"].as_bool().unwrap_or_default();
        match step["type"].as_str() {
            Some("project") => {
                if create {
                    println!("  create the project");
                    changes += 1;
                }
                if step["key"].as_bool().unwrap_or_default() {
                    println!("  issue a project key");
                    changes += 1;
                }
            }
            Some("table") if create || !columns.is_empty() => {
                let what = if create { "create table" } else { "add to table" };
                println!("  {what} {}: {columns}", step["table"].as_str().unwrap_or_default());
                changes += 1;
            }
            _ => {}
        }
    }
    Ok(changes)
}

fn describe_problem(problem: &Value) -> String {
    let code = problem["code"].as_str().unwrap_or("unknown");
    let meaning = match code {
        "columnDiffers" => "the column exists with another type or requirement",
        "columnCase" => "the column exists with a name that differs only by case",
        "columnExtraRequired" => "the table has a required column that the plan does not fill",
        "columnNewRequired" => "a new column of an existing table cannot be required",
        "sortDiffers" => "the table is sorted by other columns",
        "keyDiffers" => "the table has no such unique key; set it in the panel",
        "nameCollision" => "the name is taken by a link",
        _ => code,
    };
    let part = |name: &str| problem[name].as_str().map(|value| format!(" {value}")).unwrap_or_default();
    format!("{meaning}:{}{}{}", part("table"), part("field"), part("detail"))
}
