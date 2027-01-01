//! The text of the file as it comes, and how far one value reaches in it. Only brackets and quotes are looked at,
//! which is what makes passing over a document cheap: what is inside is checked when it is parsed.

use anyhow::{Context, Result, bail};
use std::io::Read;

/// How much is asked from the file at a time
const CHUNK: usize = 1 << 20;

pub struct Scanner {
    input: Box<dyn Read + Send>,
    buffer: Vec<u8>,
    /// What is not taken yet is `buffer[start..end]`
    start: usize,
    end: usize,
    /// Where `buffer[0]` is in the text
    offset: u64,
    /// Line of `buffer[start]`, from 1
    line: u64,
    finished: bool,
}

/// How far a value reaches
pub enum Reach {
    /// Its length: it is all in [`Scanner::bytes`]
    End(usize),
    /// It does not end within the limit
    TooLong,
    /// The file ends first
    Cut,
}

#[derive(Clone, Copy, PartialEq)]
enum Class {
    Other,
    Quote,
    Open,
    Close,
    Newline,
}

const CLASSES: [Class; 256] = {
    let mut classes = [Class::Other; 256];
    classes[b'"' as usize] = Class::Quote;
    classes[b'{' as usize] = Class::Open;
    classes[b'[' as usize] = Class::Open;
    classes[b'}' as usize] = Class::Close;
    classes[b']' as usize] = Class::Close;
    classes[b'\n' as usize] = Class::Newline;
    classes
};

/// The first quote, backslash or control character, which is all that matters inside a string. Eight bytes at a time:
/// strings are most of a file.
pub fn special(text: &[u8]) -> Option<usize> {
    const ONES: u64 = u64::from_ne_bytes([1; 8]);
    const HIGH: u64 = ONES * 0x80;
    // The lowest bit set is exact, higher ones may not be
    let below = |word: u64, limit: u8| word.wrapping_sub(ONES * u64::from(limit)) & !word & HIGH;
    let equal = |word: u64, byte: u8| below(word ^ (ONES * u64::from(byte)), 1);

    let (words, tail) = text.as_chunks::<8>();
    for (number, word) in words.iter().enumerate() {
        let word = u64::from_le_bytes(*word);
        let found = equal(word, b'"') | equal(word, b'\\') | below(word, 0x20);
        if found != 0 {
            return Some(number * 8 + found.trailing_zeros() as usize / 8);
        }
    }
    let at = tail.iter().position(|&byte| byte == b'"' || byte == b'\\' || byte < 0x20)?;
    Some(words.len() * 8 + at)
}

impl Scanner {
    pub fn new(input: Box<dyn Read + Send>) -> Self {
        Self {
            input,
            buffer: vec![0; CHUNK],
            start: 0,
            end: 0,
            offset: 0,
            line: 1,
            finished: false,
        }
    }

    /// Where the next byte is in the text
    pub fn position(&self) -> u64 {
        self.offset + self.start as u64
    }

    pub fn line(&self) -> u64 {
        self.line
    }

    /// The value that [`Scanner::value`] has found the end of
    pub fn bytes(&self, length: usize) -> &[u8] {
        &self.buffer[self.start..self.start + length]
    }

    pub fn take(&mut self, length: usize) {
        self.start += length;
    }

    /// Reads more, false at the end of the file. What is not taken yet stays.
    fn more(&mut self) -> Result<bool> {
        if self.finished {
            return Ok(false);
        }
        self.buffer.copy_within(self.start..self.end, 0);
        self.offset += self.start as u64;
        self.end -= self.start;
        self.start = 0;
        if self.buffer.len() - self.end < CHUNK / 2 {
            self.buffer.resize(self.buffer.len() * 2, 0);
        }
        loop {
            match self.input.read(&mut self.buffer[self.end..]) {
                Ok(0) => {
                    self.finished = true;
                    return Ok(false);
                }
                Ok(count) => {
                    self.end += count;
                    return Ok(true);
                }
                Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
                Err(error) => return Err(error).with_context(|| format!("cannot read the file past byte {}", self.offset + self.end as u64)),
            }
        }
    }

    /// The next byte that is not white space, not taken; none at the end of the file
    pub fn peek(&mut self) -> Result<Option<u8>> {
        loop {
            while self.start < self.end {
                match self.buffer[self.start] {
                    b' ' | b'\t' | b'\r' => {}
                    b'\n' => self.line += 1,
                    byte => return Ok(Some(byte)),
                }
                self.start += 1;
            }
            if !self.more()? {
                return Ok(None);
            }
        }
    }

    /// Finds the end of the object, array or string that starts here, without taking it
    pub fn value(&mut self, limit: usize) -> Result<Reach> {
        let (mut at, mut depth, mut lines) = (0, 0u64, 0u64);
        let mut string = false;
        loop {
            let text = &self.buffer[self.start..self.end];
            while at < text.len() {
                if string {
                    let Some(found) = special(&text[at..]) else {
                        at = text.len();
                        break;
                    };
                    at += found;
                    match text[at] {
                        b'"' => {
                            string = false;
                            at += 1;
                            if depth == 0 {
                                return Ok(self.ended(at, lines, limit));
                            }
                        }
                        b'\\' => {
                            // The escaped character has not been read yet
                            if at + 1 == text.len() {
                                break;
                            }
                            at += 2;
                        }
                        _ => bail!(
                            "line {}, byte {}: a line break or a control character inside a string, a quote is probably missing",
                            self.line + lines,
                            self.position() + at as u64
                        ),
                    }
                    continue;
                }
                match CLASSES[usize::from(text[at])] {
                    Class::Other => {}
                    Class::Quote => string = true,
                    Class::Open => depth += 1,
                    Class::Close => {
                        depth = depth.saturating_sub(1);
                        if depth == 0 {
                            return Ok(self.ended(at + 1, lines, limit));
                        }
                    }
                    Class::Newline => lines += 1,
                }
                at += 1;
            }
            if self.end - self.start > limit {
                return Ok(Reach::TooLong);
            }
            if !self.more()? {
                return Ok(Reach::Cut);
            }
        }
    }

    fn ended(&mut self, length: usize, lines: u64, limit: usize) -> Reach {
        if length > limit {
            return Reach::TooLong;
        }
        self.line += lines;
        Reach::End(length)
    }

    /// Takes a number, `true`, `false` or `null` without looking at it
    pub fn scalar(&mut self) -> Result<()> {
        loop {
            while self.start < self.end {
                if matches!(self.buffer[self.start], b',' | b'}' | b']' | b' ' | b'\t' | b'\r' | b'\n') {
                    return Ok(());
                }
                self.start += 1;
            }
            if !self.more()? {
                return Ok(());
            }
        }
    }
}
