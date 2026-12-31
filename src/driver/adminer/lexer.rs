//! SQL as Adminer writes it, into tokens, read as a stream. Only what tells where a value and a statement end: quotes,
//! escapes, comments, dollar quotes and the `DELIMITER` lines around routines and triggers.

use std::io::{self, Read};

const BUFFER: usize = 1 << 16;

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Dialect {
    Mysql,
    Postgres,
    Sqlite,
    Mssql,
}

impl Dialect {
    pub const ALL: [(Self, &str); 4] = [(Self::Mysql, "mysql"), (Self::Postgres, "postgresql"), (Self::Sqlite, "sqlite"), (Self::Mssql, "mssql")];

    pub fn name(self) -> &'static str {
        Self::ALL.iter().find(|(dialect, _)| *dialect == self).map_or("mysql", |(_, name)| name)
    }

    pub fn parse(name: &str) -> Option<Self> {
        Self::ALL.iter().find(|(_, known)| *known == name).map(|(dialect, _)| *dialect)
    }

    /// From the start of a dump: `-- Adminer 5.3.0 PostgreSQL 16.4 dump`
    pub fn detect(head: &[u8]) -> Self {
        let head = String::from_utf8_lossy(head);
        let title = head.lines().find(|line| line.starts_with("-- Adminer ")).unwrap_or_default();
        if title.contains("PostgreSQL") {
            Self::Postgres
        } else if title.contains("SQLite") {
            Self::Sqlite
        } else if title.contains("MS SQL") {
            Self::Mssql
        } else if !title.is_empty() || head.contains('`') {
            Self::Mysql
        } else {
            Self::Postgres
        }
    }
}

/// What stands before the quote of a string
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Prefix {
    None,
    /// `X'0a1b'`
    Hex,
    /// `b'0101'`
    Bits,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Token {
    /// A keyword or a name without quotes
    Word(String),
    /// A quoted name
    Name(String),
    Text(Vec<u8>, Prefix),
    Number(String),
    Punct(u8),
    /// The end of a statement
    End,
    Eof,
}

impl Token {
    pub fn is(&self, word: &str) -> bool {
        matches!(self, Self::Word(found) if found.eq_ignore_ascii_case(word))
    }
}

struct Input {
    reader: Box<dyn Read + Send>,
    buffer: Vec<u8>,
    start: usize,
    end: usize,
    line: u64,
}

impl Input {
    /// Makes `count` bytes available unless the file ends before that
    fn fill(&mut self, count: usize) -> io::Result<()> {
        if self.end - self.start >= count {
            return Ok(());
        }
        self.buffer.copy_within(self.start..self.end, 0);
        self.end -= self.start;
        self.start = 0;
        while self.end < count {
            match self.reader.read(&mut self.buffer[self.end..]) {
                Ok(0) => break,
                Ok(read) => self.end += read,
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(error) => return Err(error),
            }
        }
        Ok(())
    }

    fn peek_at(&mut self, offset: usize) -> io::Result<Option<u8>> {
        self.fill(offset + 1)?;
        Ok((self.start + offset < self.end).then(|| self.buffer[self.start + offset]))
    }

    fn peek(&mut self) -> io::Result<Option<u8>> {
        self.peek_at(0)
    }

    fn next(&mut self) -> io::Result<Option<u8>> {
        let byte = self.peek()?;
        if let Some(byte) = byte {
            self.start += 1;
            self.line += u64::from(byte == b'\n');
        }
        Ok(byte)
    }

    fn starts_with(&mut self, prefix: &[u8]) -> io::Result<bool> {
        self.fill(prefix.len())?;
        Ok(self.buffer[self.start..self.end].starts_with(prefix))
    }

    fn skip(&mut self, count: usize) -> io::Result<()> {
        for _ in 0..count {
            self.next()?;
        }
        Ok(())
    }

    /// The rest of the line, without the line break
    fn line(&mut self) -> io::Result<String> {
        let mut bytes = Vec::new();
        while let Some(byte) = self.next()? {
            if byte == b'\n' {
                break;
            }
            bytes.push(byte);
        }
        Ok(String::from_utf8_lossy(&bytes).trim().to_string())
    }

    /// Moves to `into` everything that cannot end or escape a string
    fn take_plain(&mut self, quote: u8, escapes: bool, into: &mut Vec<u8>) -> io::Result<()> {
        loop {
            self.fill(1)?;
            let available = &self.buffer[self.start..self.end];
            let stop = available.iter().position(|&byte| byte == quote || (escapes && byte == b'\\'));
            let count = stop.unwrap_or(available.len());
            into.extend_from_slice(&available[..count]);
            self.line += available[..count].iter().filter(|&&byte| byte == b'\n').count() as u64;
            self.start += count;
            if stop.is_some() || count == 0 {
                return Ok(());
            }
        }
    }
}

pub enum Item {
    Token(Token),
    /// A line of psql such as `\connect "shop"`, without the backslash
    Command(String),
}

pub struct Lexer {
    input: Input,
    pub dialect: Dialect,
    delimiter: Vec<u8>,
    /// Nothing of the current statement was read yet: only there are `DELIMITER` and `\` lines
    fresh: bool,
}

impl Lexer {
    pub fn new(reader: Box<dyn Read + Send>, dialect: Option<Dialect>) -> io::Result<Self> {
        let mut input = Input {
            reader,
            buffer: vec![0; BUFFER],
            start: 0,
            end: 0,
            line: 1,
        };
        if input.starts_with(&[0xef, 0xbb, 0xbf])? {
            input.skip(3)?;
        }
        input.fill(4096)?;
        let dialect = dialect.unwrap_or_else(|| Dialect::detect(&input.buffer[input.start..input.end]));
        Ok(Self {
            input,
            dialect,
            delimiter: b";".to_vec(),
            fresh: true,
        })
    }

    pub fn line(&self) -> u64 {
        self.input.line
    }

    pub fn token(&mut self) -> io::Result<Token> {
        loop {
            // A psql command inside a statement is not a thing Adminer writes
            if let Item::Token(token) = self.item()? {
                return Ok(token);
            }
        }
    }

    pub fn item(&mut self) -> io::Result<Item> {
        loop {
            self.skip_blank()?;
            if self.input.starts_with(&self.delimiter)? {
                self.input.skip(self.delimiter.len())?;
                self.fresh = true;
                return Ok(Item::Token(Token::End));
            }
            let Some(byte) = self.input.peek()? else {
                return Ok(Item::Token(Token::Eof));
            };
            if self.fresh && byte == b'\\' {
                self.input.next()?;
                return Ok(Item::Command(self.input.line()?));
            }
            if self.fresh && self.at_delimiter_line()? {
                let line = self.input.line()?;
                let delimiter = line["DELIMITER".len()..].trim();
                if !delimiter.is_empty() {
                    self.delimiter = delimiter.as_bytes().to_vec();
                }
                continue;
            }
            self.fresh = false;
            return self.read(byte).map(Item::Token);
        }
    }

    fn at_delimiter_line(&mut self) -> io::Result<bool> {
        for (offset, expected) in b"DELIMITER".iter().enumerate() {
            if !self.input.peek_at(offset)?.is_some_and(|byte| byte.eq_ignore_ascii_case(expected)) {
                return Ok(false);
            }
        }
        Ok(self.input.peek_at("DELIMITER".len())?.is_some_and(|byte| byte == b' ' || byte == b'\t'))
    }

    fn skip_blank(&mut self) -> io::Result<()> {
        loop {
            let Some(byte) = self.input.peek()? else { return Ok(()) };
            if byte.is_ascii_whitespace() {
                self.input.next()?;
            } else if (byte == b'-' && self.input.peek_at(1)? == Some(b'-')) || (byte == b'#' && self.dialect == Dialect::Mysql) {
                self.input.line()?;
            } else if byte == b'/' && self.input.peek_at(1)? == Some(b'*') {
                self.input.skip(2)?;
                while !self.input.starts_with(b"*/")? && self.input.next()?.is_some() {}
                self.input.skip(2)?;
            } else {
                return Ok(());
            }
        }
    }

    fn read(&mut self, byte: u8) -> io::Result<Token> {
        let mysql = self.dialect == Dialect::Mysql;
        Ok(match byte {
            b'\'' => Token::Text(self.quoted(b'\'', mysql)?, Prefix::None),
            b'"' if mysql => Token::Text(self.quoted(b'"', true)?, Prefix::None),
            b'"' => Token::Name(lossy(self.quoted(b'"', false)?)),
            b'`' => Token::Name(lossy(self.quoted(b'`', false)?)),
            b'[' if matches!(self.dialect, Dialect::Mssql | Dialect::Sqlite) => Token::Name(lossy(self.quoted(b']', false)?)),
            b'$' if self.dialect == Dialect::Postgres => match self.dollar()? {
                Some(text) => Token::Text(text, Prefix::None),
                None => self.punct()?,
            },
            b'0'..=b'9' => self.number()?,
            b'.' if self.input.peek_at(1)?.is_some_and(|next| next.is_ascii_digit()) => self.number()?,
            byte if is_word(byte) => self.word()?,
            _ => self.punct()?,
        })
    }

    fn punct(&mut self) -> io::Result<Token> {
        Ok(self.input.next()?.map_or(Token::Eof, Token::Punct))
    }

    /// From the opening quote to the closing one; a quote written twice stands for itself
    fn quoted(&mut self, close: u8, escapes: bool) -> io::Result<Vec<u8>> {
        let line = self.input.line;
        self.input.next()?;
        let unclosed = || {
            io::Error::new(
                io::ErrorKind::InvalidData,
                format!("the quote opened on line {line} is never closed, is the file cut short?"),
            )
        };
        let mut text = Vec::new();
        loop {
            self.input.take_plain(close, escapes, &mut text)?;
            let byte = self.input.next()?.ok_or_else(unclosed)?;
            if byte == close {
                if self.input.peek()? != Some(close) {
                    return Ok(text);
                }
                self.input.next()?;
                text.push(close);
                continue;
            }
            match self.input.next()?.ok_or_else(unclosed)? {
                b'0' => text.push(0),
                b'b' => text.push(8),
                b'n' => text.push(b'\n'),
                b'r' => text.push(b'\r'),
                b't' => text.push(b'\t'),
                b'Z' => text.push(26),
                // MySQL keeps the backslash of these two
                other @ (b'%' | b'_') => text.extend_from_slice(&[b'\\', other]),
                other => text.push(other),
            }
        }
    }

    /// `$$ ... $$` or `$tag$ ... $tag$`, none when it is just a dollar
    fn dollar(&mut self) -> io::Result<Option<Vec<u8>>> {
        let mut length = 1;
        while self.input.peek_at(length)?.is_some_and(|byte| byte.is_ascii_alphanumeric() || byte == b'_') && length < 64 {
            length += 1;
        }
        if self.input.peek_at(length)? != Some(b'$') {
            return Ok(None);
        }
        let mut tag = Vec::new();
        for _ in 0..=length {
            tag.extend(self.input.next()?);
        }
        let mut text = Vec::new();
        while !self.input.starts_with(&tag)? {
            match self.input.next()? {
                Some(byte) => text.push(byte),
                None => return Err(io::Error::new(io::ErrorKind::InvalidData, "a dollar quote is never closed, is the file cut short?")),
            }
        }
        self.input.skip(tag.len())?;
        Ok(Some(text))
    }

    fn number(&mut self) -> io::Result<Token> {
        let mut text = Vec::new();
        while let Some(byte) = self.input.peek()? {
            let exponent_sign = matches!(byte, b'+' | b'-') && matches!(text.last(), Some(b'e' | b'E')) && !text.starts_with(b"0x");
            if !(byte.is_ascii_alphanumeric() || byte == b'.' || byte == b'_' || exponent_sign) {
                break;
            }
            text.push(byte);
            self.input.next()?;
        }
        Ok(Token::Number(lossy(text)))
    }

    fn word(&mut self) -> io::Result<Token> {
        let mut bytes = Vec::new();
        while let Some(byte) = self.input.peek()? {
            if !(is_word(byte) || byte.is_ascii_digit() || byte == b'$') {
                break;
            }
            bytes.push(byte);
            self.input.next()?;
        }
        let word = lossy(bytes);
        if self.input.peek()? != Some(b'\'') {
            return Ok(Token::Word(word));
        }
        let mysql = self.dialect == Dialect::Mysql;
        let (prefix, escapes) = match word.as_str() {
            "E" | "e" => (Prefix::None, true),
            "N" | "n" => (Prefix::None, mysql),
            "X" | "x" => (Prefix::Hex, false),
            "B" | "b" => (Prefix::Bits, false),
            // A character set of MySQL: `_binary'...'`
            _ if word.starts_with('_') => (Prefix::None, mysql),
            _ => return Ok(Token::Word(word)),
        };
        Ok(Token::Text(self.quoted(b'\'', escapes)?, prefix))
    }
}

fn is_word(byte: u8) -> bool {
    byte.is_ascii_alphabetic() || byte == b'_' || byte >= 0x80
}

fn lossy(bytes: Vec<u8>) -> String {
    String::from_utf8(bytes).unwrap_or_else(|error| String::from_utf8_lossy(error.as_bytes()).into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tokens(sql: &str, dialect: Dialect) -> Vec<Token> {
        let mut lexer = Lexer::new(Box::new(io::Cursor::new(sql.as_bytes().to_vec())), Some(dialect)).unwrap();
        std::iter::from_fn(|| Some(lexer.token().unwrap()).filter(|token| *token != Token::Eof)).collect()
    }

    fn text(value: &str) -> Token {
        Token::Text(value.as_bytes().to_vec(), Prefix::None)
    }

    #[test]
    fn escapes_of_mysql() {
        assert_eq!(tokens(r#"'it\'s; \\ "x" \n\0''.'"#, Dialect::Mysql), [text("it's; \\ \"x\" \n\0'.")]);
        assert_eq!(tokens("`a``b`;", Dialect::Mysql), [Token::Name("a`b".into()), Token::End]);
    }

    #[test]
    fn standard_strings_keep_backslashes() {
        assert_eq!(
            tokens(r"'C:\', E'a\\b\'c' x'0a'", Dialect::Postgres),
            [text("C:\\"), Token::Punct(b','), text("a\\b'c"), Token::Text(b"0a".to_vec(), Prefix::Hex)]
        );
    }

    #[test]
    fn comments_delimiters_and_dollars() {
        let sql = "-- a;\n/* b; */ x;\nDELIMITER ;;\ny; z;;\nDELIMITER ;\nDO $$ ; $$;";
        let word = |value: &str| Token::Word(value.to_string());
        assert_eq!(
            tokens(sql, Dialect::Postgres),
            [
                word("x"),
                Token::End,
                word("y"),
                Token::Punct(b';'),
                word("z"),
                Token::End,
                word("DO"),
                text(" ; "),
                Token::End
            ]
        );
    }

    #[test]
    fn long_strings_cross_the_buffer() {
        let long = "a'b\n".repeat(BUFFER);
        let sql = format!("'{}';", long.replace('\'', "''"));
        assert_eq!(tokens(&sql, Dialect::Sqlite), [text(&long), Token::End]);
    }
}
