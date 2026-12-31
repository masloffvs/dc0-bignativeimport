use super::*;
use flate2::{Compression, write::GzEncoder};
use std::io::Write;
use std::path::PathBuf;

/// The shape of a MySQL export of Adminer, with everything it may put around the rows
const MYSQL: &str = r#"-- Adminer 5.3.0 MySQL 8.4.3 dump

SET NAMES utf8;
SET time_zone = '+00:00';
SET foreign_key_checks = 0;
SET sql_mode = 'NO_AUTO_VALUE_ON_ZERO';

DROP TABLE IF EXISTS `users`;
CREATE TABLE `users` (
  `id` int(10) unsigned NOT NULL AUTO_INCREMENT,
  `userName` varchar(255) CHARACTER SET utf8mb4 COLLATE utf8mb4_unicode_ci NOT NULL DEFAULT '' COMMENT 'a; (b)',
  `active` tinyint(1) DEFAULT NULL,
  `hash` binary(2) DEFAULT NULL,
  `flags` bit(3) DEFAULT NULL,
  `meta` longtext DEFAULT NULL CHECK (json_valid(`meta`)),
  `length` int(11) GENERATED ALWAYS AS (char_length(`userName`)) STORED,
  PRIMARY KEY (`id`),
  KEY `userName` (`userName`(10))
) ENGINE=InnoDB AUTO_INCREMENT=4 DEFAULT CHARSET=utf8mb4;

INSERT INTO `users` (`id`, `userName`, `active`, `hash`, `flags`, `meta`) VALUES
(1,	'O\'Brien;\n\"x\" \\ (y),',	1,	UNHEX('0AFF'),	CONVERT(b'101', UNSIGNED),	'{\"a\":1}'),
(2,	'',	NULL,	NULL,	CONV('11', 2, 10) + 0,	NULL);
INSERT INTO `users` (`id`, `userName`, `active`, `hash`, `flags`, `meta`) VALUES
(3,	'NULL',	0,	X'ff00',	-1,	'_')
ON DUPLICATE KEY UPDATE `id` = VALUES(`id`), `userName` = VALUES(`userName`);

DELIMITER ;;
CREATE TRIGGER `users_bi` BEFORE INSERT ON `users` FOR EACH ROW BEGIN INSERT INTO `users` (`id`) VALUES (9); END;;
DELIMITER ;

DROP TABLE IF EXISTS `empty`;
CREATE TABLE `empty` (`id` bigint NOT NULL, `name` text, PRIMARY KEY (`id`));

DROP VIEW IF EXISTS `names`;
CREATE TABLE `names` (`userName` varchar(255));

DROP TABLE IF EXISTS `names`;
CREATE ALGORITHM=UNDEFINED SQL SECURITY DEFINER VIEW `names` AS select `users`.`userName` from `users`;

-- 2025-01-01 10:00:00 UTC
"#;

const POSTGRES: &str = r#"-- Adminer 5.3.0 PostgreSQL 17.2 dump

\connect "shop";

DROP TABLE IF EXISTS "public"."orders", "public"."log";

CREATE SEQUENCE "public".orders_id_seq INCREMENT 1 MINVALUE 1 MAXVALUE 2147483647 CACHE 1;

CREATE TABLE "public"."orders" (
    "id" integer DEFAULT nextval('"public".orders_id_seq') NOT NULL,
    "title" character varying(100),
    "paid" boolean NOT NULL,
    "at" timestamp(6) with time zone,
    "raw" bytea,
    "tags" text[],
    CONSTRAINT "orders_pkey" PRIMARY KEY ("id")
);

DO $$ BEGIN PERFORM setval('"public".orders_id_seq', 2); END $$;

INSERT INTO "public"."orders" ("id", "title", "paid", "at", "raw", "tags") OVERRIDING SYSTEM VALUE VALUES
(1,	 E'C:\\temp; it''s',	't',	'2024-01-02 10:00:00.5+03',	decode('00ff', 'hex'),	'{a,b}'),
(2,	'C:\',	'f',	NULL,	NULL,	NULL::text[]);

ALTER TABLE ONLY "public"."orders" ADD CONSTRAINT "orders_fk" FOREIGN KEY ("id") REFERENCES "public"."log" ("id");
"#;

struct Temp(PathBuf);

impl Temp {
    fn new(name: &str, content: &[u8]) -> Self {
        let path = std::env::temp_dir().join(format!("bni-{}-{name}", std::process::id()));
        std::fs::write(&path, content).unwrap();
        Self(path)
    }
}

impl Drop for Temp {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

fn records(path: &Path, options: &Options) -> (Vec<String>, Vec<Vec<Option<String>>>) {
    let mut source = open(path, options).unwrap();
    let mut record = Vec::new();
    let mut all = Vec::new();
    while source.next_record(&mut record).unwrap() {
        all.push(record.clone());
    }
    (source.headers().to_vec(), all)
}

fn row(values: &[Option<&str>]) -> Vec<Option<String>> {
    values.iter().map(|value| value.map(str::to_string)).collect()
}

#[test]
fn mysql() {
    let dump = Temp::new("mysql.sql", MYSQL.as_bytes());
    let tables = survey(&dump.0, &Options::new(), 2).unwrap();
    // The stand-in of the view is not a table
    assert_eq!(
        tables.iter().map(|table| (table.name.as_str(), table.rows)).collect::<Vec<_>>(),
        [("users", 3), ("empty", 0)]
    );
    let users = &tables[0];
    assert_eq!(users.headers, ["id", "userName", "active", "hash", "flags", "meta"]);
    assert_eq!(users.sample.len(), 2);
    let kinds: Vec<&str> = users.declared.iter().map(|declared| declared.as_ref().unwrap().kind.as_str()).collect();
    assert_eq!(kinds, ["int(10) unsigned", "varchar(255)", "tinyint(1)", "binary(2)", "bit(3)", "json"]);
    assert!(users.declared[0].as_ref().unwrap().primary_key);
    assert!(!users.declared[1].as_ref().unwrap().primary_key);
    assert_eq!(tables[1].headers, ["id", "name"]);

    let (_, rows) = records(&dump.0, &users.options);
    assert_eq!(
        rows,
        [
            row(&[Some("1"), Some("O'Brien;\n\"x\" \\ (y),"), Some("1"), Some("0AFF"), Some("5"), Some("{\"a\":1}")]),
            row(&[Some("2"), Some(""), None, None, Some("3"), None]),
            row(&[Some("3"), Some("NULL"), Some("0"), Some("ff00"), Some("-1"), Some("_")]),
        ]
    );
    assert_eq!(records(&dump.0, &tables[1].options).1.len(), 0);
    let missing = Options::from_iter([("table".to_string(), Value::from("orders"))]);
    assert!(open(&dump.0, &missing).is_err());
}

#[test]
fn postgresql() {
    let dump = Temp::new("postgresql.sql", POSTGRES.as_bytes());
    let tables = survey(&dump.0, &Options::new(), 10).unwrap();
    assert_eq!(tables.len(), 1);
    assert_eq!((tables[0].context.as_str(), tables[0].name.as_str()), ("public", "orders"));
    assert_eq!(tables[0].options["table"], "public.orders");
    assert_eq!(tables[0].options["dialect"], "postgresql");
    let kinds: Vec<&str> = tables[0].declared.iter().map(|declared| declared.as_ref().unwrap().kind.as_str()).collect();
    assert_eq!(kinds, ["integer", "character varying(100)", "boolean", "timestamp(6) with time zone", "bytea", "text[]"]);
    let (_, rows) = records(&dump.0, &tables[0].options);
    assert_eq!(
        rows,
        [
            row(&[Some("1"), Some("C:\\temp; it's"), Some("t"), Some("2024-01-02 10:00:00.5+03"), Some("00ff"), Some("{a,b}")]),
            row(&[Some("2"), Some("C:\\"), Some("f"), None, None, None]),
        ]
    );
}

#[test]
fn adminer_4_leaves_the_schema_out_of_inserts() {
    let sql = r#"-- Adminer 4.8.1 PostgreSQL 15.4 dump
\connect "shop";
CREATE TABLE "public"."a" ("id" integer NOT NULL) WITH (oids = false);
INSERT INTO "a" ("id") VALUES
(1);
CREATE TABLE "audit"."a" ("id" integer NOT NULL, "who" text);
INSERT INTO "a" ("id", "who") VALUES
(2, 'x');
"#;
    let dump = Temp::new("four.sql", sql.as_bytes());
    let tables = survey(&dump.0, &Options::new(), 10).unwrap();
    assert_eq!(
        tables.iter().map(|table| (table.context.as_str(), table.rows)).collect::<Vec<_>>(),
        [("public", 1), ("audit", 1)]
    );
    assert_eq!(records(&dump.0, &tables[0].options).1, [row(&[Some("1")])]);
}

#[test]
fn gzip_of_several_members() {
    // Adminer compresses every megabyte of the output on its own
    let (head, tail) = MYSQL.split_at(MYSQL.len() / 2);
    let mut bytes = Vec::new();
    for part in [head, tail] {
        let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
        encoder.write_all(part.as_bytes()).unwrap();
        bytes.extend(encoder.finish().unwrap());
    }
    let dump = Temp::new("members.sql.gz", &bytes);
    let tables = survey(&dump.0, &Options::new(), 10).unwrap();
    assert_eq!(tables[0].rows, 3);
    assert_eq!(tables.len(), 2);
}

#[test]
fn a_dump_cut_short_is_an_error() {
    let cut = &MYSQL[..MYSQL.find("(2,\t''").unwrap() + 4];
    let dump = Temp::new("cut.sql", cut.as_bytes());
    assert!(survey(&dump.0, &Options::new(), 10).is_err());
}

#[test]
fn data_without_create_table() {
    let dump = Temp::new(
        "data.sql",
        b"-- Adminer 4.8.1 MySQL 5.7.40 dump\nINSERT INTO `t` (`a`, `b`) VALUES\n(1,\t'x');\nINSERT INTO `t` (`b`, `a`) VALUES ('y', 2);\n",
    );
    let tables = survey(&dump.0, &Options::new(), 10).unwrap();
    assert_eq!(tables[0].declared, [None, None]);
    assert_eq!(records(&dump.0, &tables[0].options).1, [row(&[Some("1"), Some("x")]), row(&[Some("2"), Some("y")])]);
}
