# BigNativeImport

A command line tool that imports large local files into [dc0](https://github.com/masloffvs/dc0). It detects what every
column holds, writes the dc0 schema, cleans the values and sends the rows.

```
file -> driver -> detector -> plan (you can edit it) -> filters -> dc0
```

It reads CSV and its relatives, gzipped or not (`.csv.gz`), [JSON and BSON](#json-and-bson),
[SQL dumps of Adminer](#sql-dumps-of-adminer) and [folders with documents](#folders-with-documents), whose files it
uploads.

## Install

Take a build for Linux or Windows from the releases, or build it yourself:

```sh
cargo build --release
```

The binary is `target/release/bignativeimport`.

`assets/PhoneNumberMetadata.xml` holds the numbering plans of [libphonenumber](https://github.com/google/libphonenumber)
(Apache-2.0), the copy that comes with the `phonenumber` crate. Update both together.

## Use

```sh
# 1. Look at the file and write contacts.plan.json and contacts.schema.json
bignativeimport plan contacts.csv --project crm --table contacts

# 2. Create the project and the table (asks for your dc0 password, prints the project key once)
#    With a saved server (below) --server, --user and the key are not needed
bignativeimport apply contacts.plan.json --server http://192.168.1.10 --user admin

# 3. Check everything without sending anything, then import
bignativeimport import contacts.plan.json --dry-run --preview contacts.preview.ndjson
DC0_KEY=dc0_... bignativeimport import contacts.plan.json --server http://192.168.1.10
```

Instead of step 2 you can upload `contacts.schema.json` with **Import from JSON** in the dc0 console.

`inspect` shows what was detected without writing files. `schema` writes the schema file again after you edit the plan.
`--help` of every command lists its options.

| Variable | Instead of |
| --- | --- |
| `DC0_SERVER` | `--server` |
| `DC0_KEY` | `--key` |
| `DC0_USER` | `--user` |
| `DC0_PASSWORD` | the password prompt of `apply` and `server add` |

What is given on the command line or in a variable wins over what is saved.

## Saved servers

Save a server once and neither the password nor the key of a project is asked again:

```sh
bignativeimport server add http://192.168.1.10 --user admin --name home   # asks the password and checks it
bignativeimport apply contacts.plan.json      # signs in by itself and saves the key it issues
bignativeimport import contacts.plan.json     # takes that key
```

With one saved server it is used; with several you are asked which one, every time: nothing is picked for you.
`--server` takes a saved name or an address. `apply` to a server that is not saved offers to save it. A key of a project
that already had one is asked at the first `import` and saved, or given with `server key home <project>`.
`server list` shows what is saved, `server remove home` forgets it. A password changed in the console is asked again.
Without a terminal (a script, a scheduled task) nothing is asked: name the server with `--server` if several are saved.

Passwords and keys are in `%APPDATA%\bignativeimport\servers.json`, elsewhere in `~/.config/bignativeimport/`;
`BIGNATIVEIMPORT_SERVERS` names another file. On Windows they are sealed with DPAPI: only your account on this machine
can read them. Elsewhere they are **written as they are**, in a file that only you may read: on a shared machine, or if
root is not to be trusted, do not save them and use the variables below.

## SQL dumps of Adminer

A file ending in `.sql` or `.sql.gz` is read as a dump that Adminer exported in the SQL format: from MySQL, MariaDB,
PostgreSQL or SQLite, gzipped or not (MS SQL is read too, but is the least tried). Dumps of other tools are not a goal:
`COPY` of `pg_dump`, for one, is refused.

```sh
# A plan and a schema file for every table: shop.users.plan.json, shop.orders.plan.json, ...
bignativeimport plan shop.sql.gz --project shop

# Both take all the plans at once; apply shows the whole change and asks once
bignativeimport apply shop.users.plan.json shop.orders.plan.json --server http://192.168.1.10 --user admin
DC0_KEY=dc0_... bignativeimport import shop.users.plan.json shop.orders.plan.json --server http://192.168.1.10
```

In PowerShell `(Get-ChildItem shop.*.plan.json)` stands for the list of plans, in a shell `shop.*.plan.json`.
`--from-table users` (or `public.users`) plans one table only.

The database already says what its columns are, so nothing is guessed and **no value is cleaned**: text stays exactly
as it is, an empty string stays a value and only `NULL` is missing. Add filters such as `email` or `phone:RU` to a plan
if you want cleaning.

| Column in the database | dc0 type |
| --- | --- |
| `boolean`, `bit(1)`, `tinyint(1)` holding only 0 and 1 | `boolean` |
| integers, `year` | `integer` |
| `decimal`, `numeric`, `float`, `double`, `real` | `number` |
| `date`, `datetime`, `timestamp` | `datetime` |
| `json`, `jsonb`, MariaDB `longtext` checked by `json_valid` | `json` |
| everything else: text, `uuid`, `enum`, `time`, arrays, shapes (WKT) | `string` |

- A type dc0 cannot hold the values of becomes `string`, with a note: a `bigint unsigned` above 2^63, a `decimal` with
  more than 15 digits, `infinity` in a date.
- A date such as `0000-00-00` is left out of its row, as is a JSON `null`. The import counts them.
- Binary values are written in hex.
- Times without a zone get `--timezone`; `TIMESTAMP` of MySQL is in UTC in a dump.
- The primary key becomes `idFrom` and its columns `required`: a newer dump gives the same rows the same `_id` (see
  "Running it again"). Put it into `uniqueKey` too, before `apply`, if a newer dump should always replace rows.
- A table keeps the names of its columns where dc0 takes them (`userName` stays). Views, triggers, routines, indexes
  and foreign keys are not imported. A table without rows is created empty.
- A dump without `CREATE TABLE` (data only) has its types guessed from the values.

## JSON and BSON

`.json`, `.ndjson`, `.jsonl` and `.bson`, each gzipped or not. Made for files of several gigabytes: one document at a
time is in memory.

```sh
bignativeimport plan users.bson --project shop          # or users.json
bignativeimport apply users.plan.json --server http://192.168.1.10 --user admin
DC0_KEY=dc0_... bignativeimport import users.plan.json --server http://192.168.1.10
```

- **JSON**: one object on a line (what `mongoexport` writes), an array (`--jsonArray`, pretty printed or not), objects
  following each other, or an object that wraps the array, such as `{"data": [...]}`. UTF-8, or UTF-16 with a byte
  order mark.
- **BSON**: what `mongodump` writes, `--gzip` too. One file is one collection; `*.metadata.json` beside it is not needed.
  Give the files one by one: a folder is taken for [documents to upload](#folders-with-documents).
- MongoDB Extended JSON and BSON give the same rows: an id is its 24 hex digits, a date is ISO 8601 in UTC, a UUID is
  written as usual, other binary values in hex, a regular expression as `/pattern/options`.

`plan` reads the whole file once, so that a field found only in the last document is there and every type fits every
value. Then:

- A top level field is a column. Objects and arrays stay whole in a `json` column, nothing is flattened.
- `boolean`, `integer`, `number`, `datetime` (ISO 8601 with a zone) and `json` are used when every value is one, otherwise
  the column is `string`. Decimals of MongoDB (`Decimal128`) and integers over 64 bits are texts, every digit kept;
  change the type in the plan to `number` if the rounding of a float is fine.
- `null` and a missing field are a missing value, an empty string stays a value. Values are not cleaned.
- `_id` becomes the column `id` and rows are told apart by it: a newer export updates them instead of adding them again.
- dc0 takes 200 columns in a table, the fields after that are skipped. Read the notes of `plan`.
- A document with a field that the plan does not have (`--file` with another export) is rejected: run `plan` again.
- A damaged or cut short file is an error. A plain `.bson` cut exactly between two documents cannot be noticed.
- A document over 64 MB stops the run; a row over 8 MB is rejected.

## Folders with documents

Documents come to be digitized as folders in folders:

```
scans/
  ПТС Петров/          1.jpg  2.jpg
  2026/Паспорт Сидоров/  разворот.pdf
```

Give the folder instead of a file. The files are uploaded to the disk for files of dc0 and rows point to them:

```sh
bignativeimport plan scans --project office --table documents   # scans.plan.json next to the folder
bignativeimport apply scans.plan.json --server http://192.168.1.10 --user admin
DC0_KEY=dc0_... bignativeimport import scans.plan.json --server http://192.168.1.10
```

Nothing is recognized here: what the documents say is read by whatever you have set up in dc0, such as a table of
documents or a flow that starts when a row is added to the table.

| Column | Holds |
| --- | --- |
| `folder` | name of the folder of the file, `ПТС Петров`; empty for files lying in `scans` itself |
| `path` | path of that folder inside `scans`, `2026/Паспорт Сидоров` |
| `name` | name of the file |
| `number` | number of the file in its folder, `2.jpg` comes before `10.jpg` |
| `size` | bytes |
| `file` | the uploaded file, a column of type `file` |

That is a row for every file, which is what a table of documents reads. `--per folder` makes a row for every folder
instead, with `folder`, `path`, `count` and the files in `file_1`, `file_2`..., as many as the largest folder has. A
folder that gets more files than the plan has columns is rejected: run `plan` again.

- To fill a table you already have, edit the plan before `apply`: `target.table`, the `name` of the columns the table
  calls otherwise, `"skip": true` on those it does not need. A table of documents is made in the console.
- Running the same command again imports **only new and changed files**. `<plan>.files.ndjson` next to the plan
  remembers what is uploaded and sent, so keep it. It holds the names of your files. `--restart` sends every row again
  without uploading the files again.
- A row is identified by the name of the folder you import, the path inside it and the size of the file (with
  `--per folder`: by the two paths). Give batches that go to one table different folder names if the folders inside
  them may be called the same.
- Empty files and files over 1 GB are rejected, with `--per folder` the whole folder with them. Hidden files,
  `Thumbs.db`, `desktop.ini`, `~$...`, `__MACOSX` and links are passed over.
- Archives are not unpacked: unpack them first.

## What is detected

The detector reads the headers and the first 20,000 records (`--sample`). Headers in Cyrillic are understood: they are
transliterated, and so are the column names.

| Column | Found by | dc0 type | What happens to the values |
| --- | --- | --- | --- |
| Phone | header, or unmistakable values | `string` | `8 (916) 123-45-67` -> `+79161234567` |
| Email | header or values | `string` | trimmed, lower case |
| Name of a person | header (full, first, last, middle name), or Russian patronymics | `string` | `O'BRIEN JOHN` -> `O'Brien John` |
| City, region, country | header | `string` | `NEW YORK` -> `New York` |
| Identifier | header (`id`, `inn`, `zip`, `sku`...), leading zeros, very long digits | `string` | kept as it is |
| Date and time | values | `datetime` | `31.03.2024` -> `2024-03-31` |
| Number, integer | values | `number`, `integer` | `1 234,50` -> `1234.5` |
| Yes or no | values | `boolean` | |
| JSON | values | `json` | |
| Anything else | | `string` | trimmed |

Every column also loses invisible characters, and `NULL`, `N/A`, `-` become a missing value. Names and places are only
recapitalized when a word is all lower or all upper case: `McDonald` stays.

Detection is a guess. Read the plan before you import.

- `--region US` sets the country of phone numbers written without a code. For Cyrillic data it is `RU` unless you say
  otherwise; for other data there is no default.
- `--timezone +03:00` is the zone of times that have none. The default is UTC.
- Day and month that cannot be told apart are read as day first.

## The plan

```json
{
  "bni": 1,
  "source": { "driver": "csv", "path": "contacts.csv", "options": { "delimiter": ";", "encoding": "windows-1251", "header": true } },
  "target": { "project": "crm", "table": "contacts", "sortBy": [], "uniqueKey": [], "idFrom": [] },
  "columns": [
    { "source": "Phone", "index": 0, "name": "phone", "type": "string", "semantic": "phone", "required": false, "filters": ["trim", "nulls", "phone:RU"], "onInvalid": "keep", "skip": false }
  ]
}
```

| Field | Meaning |
| --- | --- |
| `name` | column in dc0: Latin letters, digits, `_` |
| `type` | `string`, `integer`, `number`, `boolean`, `datetime`, `strings` (the value is split by `;`), `json` |
| `filters` | applied in order, see below |
| `onInvalid` | a value that a filter or the type refuses: `reject` the row, `null` the value, or `keep` it as it was (`string` only) |
| `required` | a row without the value is rejected |
| `skip` | the column is not imported |
| `sortBy`, `uniqueKey`, `retentionDays` | layout of the table, as in a dc0 schema file; their columns must be `required` |
| `idFrom` | columns that the `_id` of a row is made of, see "Running it again" |

### Filters

| Filter | Does |
| --- | --- |
| `trim` | spaces at both ends, invisible characters |
| `spaces` | runs of spaces become one |
| `nulls` | `NULL`, `N/A`, `-` become a missing value |
| `lower`, `upper` | case |
| `name`, `title` | capitalization of names of people and places |
| `phone`, `phone:RU` | E.164; the argument is the country of numbers without a code |
| `email` | checks and lower cases |
| `integer`, `number`, `number:,` | the argument is the decimal separator |
| `boolean` | `yes`, `no`, `1`, `0` and the like |
| `date:dmy`, `date:mdy:+03:00` | ISO 8601; the second argument is the zone of times without one |

## Big files

- The file is read as a stream, memory does not grow with it. A dump is read once more for every table imported, JSON
  and BSON once more for `plan`.
- A gzipped file needs no unpacking.
- Rows are sent in batches (`--batch-size`, up to 10,000 rows and 4 MB) by several threads (`--jobs`, one for a core by
  default, from 4 to 16). Each thread also cleans its rows. The server takes more at once when it runs more replicas of
  its intake (`INTAKE_REPLICAS` of dc0).
- A server that is busy, restarting or out of room for its queue is waited for, with pauses of up to a minute, for up to
  24 hours (`--wait-hours`). One that has never answered is given up after 10 attempts.
- The progress bar shows rows per second and the time left.
- Batches, not `/api/ingest/<table>/stream`: a batch is taken as a whole or not at all, so a refused row is known
  exactly and a repeat is safe. The stream address is no faster for requests of this size.

## Rejected rows

dc0 refuses a whole request for one bad row, so every row is checked before it is sent. What cannot be imported goes to
`<plan>.rejects.csv`: the number of the record, the reason, and the record as it was. Fix them and import that file, or
edit the plan and run again. The file holds your data as it is: treat it as carefully as the source.

## Running it again

The position is saved to `<plan>.state.json` after every batch. An interrupted import continues with the same command;
the records before the position are read again but not cleaned or sent, which is far faster than importing them was.
`--restart` starts from the beginning. Folders are different, see [above](#folders-with-documents).
The same plan sent to another server has a position and rejects of its own: `<plan>.<server>.state.json`.

Every row gets an `_id` made of the file and the position of the row, so rows sent twice are merged by dc0 into one (rows
sent again in another calendar month are not: dc0 merges within a month). If the file changes, all the `_id`s change.
Set `idFrom` to columns that identify a row, or `uniqueKey`, to update rows from a newer file instead.

## Adding a driver or a filter

- **Driver**: a file or folder in `src/driver` that implements `RecordSource`, and a line in `DRIVERS`
  (`src/driver/mod.rs`). It only turns a file into records of strings, a missing value being none. A driver of files
  with several tables also has a `survey`, one of sources that change between runs an `identity`. A format of documents only reads one document after
  another: implement `Documents` (`src/driver/documents.rs`), which does the rest.
- **Filter**: a function in `src/filters`, a variant and its name in `Filter` (`src/filters/mod.rs`). Teach the detector
  when to use it in `src/detect.rs`.

`src/convert.rs` mirrors the checks of dc0 (`apps/server/src/projects/rows.ts`), and `src/plan.rs` writes its schema file
(`projects/manifest.ts`): a change of either in dc0 belongs here too.
