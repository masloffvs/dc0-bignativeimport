# BigNativeImport

A command line tool that imports large local files into [dc0](https://github.com/masloffvs/dc0). It detects what every
column holds, writes the dc0 schema, cleans the values and sends the rows.

```
file -> driver -> detector -> plan (you can edit it) -> filters -> dc0
```

The first driver reads CSV and its relatives.

## Install

Take a build for Linux or Windows from the releases, or build it yourself:

```sh
cargo build --release
```

The binary is `target/release/bignativeimport`.

## Use

```sh
# 1. Look at the file and write contacts.plan.json and contacts.schema.json
bignativeimport plan contacts.csv --project crm --table contacts

# 2. Create the project and the table (asks for your dc0 password, prints the project key once)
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
| `DC0_PASSWORD` | the password prompt of `apply` |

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

- The file is read as a stream, memory does not grow with it.
- Rows are sent in batches (`--batch-size`, up to 10,000 rows and 8 MB) by several connections (`--jobs`).
- A server that is busy or restarting is retried with growing pauses.

## Rejected rows

dc0 refuses a whole request for one bad row, so every row is checked before it is sent. What cannot be imported goes to
`<plan>.rejects.csv`: the number of the record, the reason, and the record as it was. Fix them and import that file, or
edit the plan and run again. The file holds your data as it is: treat it as carefully as the source.

## Running it again

The position is saved to `<plan>.state.json` after every batch. An interrupted import continues with the same command.
`--restart` starts from the beginning.

Every row gets an `_id` made of the file and the position of the row, so rows sent twice are merged by dc0 into one (rows
sent again in another calendar month are not: dc0 merges within a month). If the file changes, all the `_id`s change.
Set `idFrom` to columns that identify a row, or `uniqueKey`, to update rows from a newer file instead.

## Adding a driver or a filter

- **Driver**: a file in `src/driver` that implements `RecordSource`, and a line in `DRIVERS` (`src/driver/mod.rs`). It only
  turns a file into records of strings.
- **Filter**: a function in `src/filters`, a variant and its name in `Filter` (`src/filters/mod.rs`). Teach the detector
  when to use it in `src/detect.rs`.

`src/convert.rs` mirrors the checks of dc0 (`apps/server/src/projects/rows.ts`), and `src/plan.rs` writes its schema file
(`projects/manifest.ts`): a change of either in dc0 belongs here too.
