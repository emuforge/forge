//! An assembler for the MCS-48, so that a console's program of our own (a BIOS, a test program) is
//! source in a repository and is built without any tool from outside.
//!
//! The syntax is Intel's, as in the MCS-48 manual: one instruction to a line, the mnemonic and its
//! operands separated by commas, `;` to the end of the line a comment.
//!
//! - **Labels:** `name:` at the start of a line. A name that starts with `.` belongs to the last
//!   label without one, so `.loop` can be used again under each routine.
//! - **Constants:** `name equ expression` or `name = expression`.
//! - **Directives:** `org address`; `db` with numbers and `"text"`; `dw` (two bytes, low first);
//!   `ds count[, fill]`.
//! - **Numbers:** `$1F`, `0x1F`, `1Fh`, `%101`, `0b101`, `31`, `'c'`; `$` alone is the address of
//!   the line.
//! - **Expressions:** `+ - * / % & | ^ << >> ~`, unary `-`, parentheses, and `low(x)`, `high(x)`.
//! - **Checks:** a conditional jump to another page, a value that does not fit its byte, and a name
//!   that is not defined are errors, with the line.
//!
//! ```
//! let image = forge_mcs48::asm::assemble("
//!         org $400
//! start:  mov a,#3
//! .loop:  djnz r2,.loop
//!         jmp start
//! ").unwrap();
//! assert_eq!(&image.bytes[0x400..0x406], &[0x23, 0x03, 0xEA, 0x02, 0x84, 0x00]);
//! assert_eq!(image.labels["start"], 0x400);
//! ```

use std::collections::BTreeMap;
use std::fmt;

/// What a program assembled to.
#[derive(Clone, Debug, Default)]
pub struct Image {
    /// The bytes from address 0 to the last one written. What no line wrote is 0.
    pub bytes: Vec<u8>,
    /// Which addresses a line wrote.
    pub written: Vec<bool>,
    /// Every label and constant, with its value.
    pub labels: BTreeMap<String, i64>,
}

/// A line that could not be assembled.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Error {
    /// Its number, from 1.
    pub line: usize,
    /// What is wrong.
    pub message: String,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "line {}: {}", self.line, self.message)
    }
}

impl std::error::Error for Error {}

/// Assembles a program.
///
/// # Errors
/// Every line that could not be assembled.
pub fn assemble(source: &str) -> Result<Image, Vec<Error>> {
    let mut lines = Vec::new();
    let mut errors = Vec::new();
    let mut scope = String::new();
    for (number, text) in source.lines().enumerate() {
        match parse_line(text, &mut scope) {
            Ok(line) => lines.push((number + 1, line)),
            Err(message) => errors.push(Error { line: number + 1, message }),
        }
    }
    if !errors.is_empty() {
        return Err(errors);
    }
    // Pass 1: where each line goes, and the labels.
    let mut labels: BTreeMap<String, i64> = BTreeMap::new();
    let mut constants: Vec<(usize, String, Expr)> = Vec::new();
    let mut pc: i64 = 0;
    for (number, line) in &lines {
        if let Some(label) = &line.label {
            define(&mut labels, label, pc, *number, &mut errors);
        }
        match &line.body {
            Body::None => {}
            // A constant of known values is defined at once, so that an `org` or `ds` after it can
            // use it; one that names later labels waits until they are all known.
            Body::Equ(name, expr) => match expr.eval(&labels, pc) {
                Ok(v) => define(&mut labels, name, v, *number, &mut errors),
                Err(_) => constants.push((*number, name.clone(), expr.clone())),
            },
            Body::Org(expr) => match expr.eval(&labels, pc) {
                Ok(v) => pc = v,
                Err(m) => errors.push(Error { line: *number, message: m }),
            },
            Body::Data(items, width) => pc += data_size(items, *width),
            Body::Space(count, _) => match count.eval(&labels, pc) {
                Ok(v) => pc += v,
                Err(m) => errors.push(Error { line: *number, message: m }),
            },
            Body::Instruction(i) => pc += i64::from(i.size),
        }
    }
    // Constants may name labels or later constants.
    let mut left = constants;
    loop {
        let before = left.len();
        let mut still = Vec::new();
        for (number, name, expr) in left {
            match expr.eval(&labels, 0) {
                Ok(v) => define(&mut labels, &name, v, number, &mut errors),
                Err(_) => still.push((number, name, expr)),
            }
        }
        if still.is_empty() {
            break;
        }
        if still.len() == before {
            for (number, _, expr) in still {
                let message = expr.eval(&labels, 0).err().unwrap_or_default();
                errors.push(Error { line: number, message });
            }
            break;
        }
        left = still;
    }
    if !errors.is_empty() {
        return Err(errors);
    }
    // Pass 2: the bytes.
    let mut image = Image { labels, ..Image::default() };
    let mut pc: i64 = 0;
    for (number, line) in &lines {
        let mut out = |pc: &mut i64, byte: u8, errors: &mut Vec<Error>| {
            let Ok(at) = usize::try_from(*pc) else {
                errors.push(Error { line: *number, message: format!("address {pc} is below 0") });
                return;
            };
            if at >= 0x1000 {
                errors.push(Error {
                    line: *number,
                    message: format!("address ${at:X} is above $FFF"),
                });
                return;
            }
            if image.bytes.len() <= at {
                image.bytes.resize(at + 1, 0);
                image.written.resize(at + 1, false);
            }
            if image.written[at] {
                errors
                    .push(Error { line: *number, message: format!("${at:03X} is written twice") });
            }
            image.bytes[at] = byte;
            image.written[at] = true;
            *pc += 1;
        };
        let labels = &image.labels;
        let result: Result<Vec<u8>, String> = match &line.body {
            Body::None | Body::Equ(..) => Ok(Vec::new()),
            Body::Org(expr) => {
                pc = expr.eval(labels, pc).unwrap_or(pc);
                Ok(Vec::new())
            }
            Body::Data(items, width) => data_bytes(items, *width, labels, pc),
            Body::Space(count, fill) => (|| {
                let n = count.eval(labels, pc)?;
                let f = match fill {
                    Some(f) => byte(f.eval(labels, pc)?)?,
                    None => 0,
                };
                Ok(vec![f; usize::try_from(n).map_err(|_| "a negative count".to_string())?])
            })(),
            Body::Instruction(i) => i.encode(labels, pc),
        };
        match result {
            Ok(bytes) => {
                for b in bytes {
                    out(&mut pc, b, &mut errors);
                }
            }
            Err(message) => {
                errors.push(Error { line: *number, message });
                if let Body::Instruction(i) = &line.body {
                    pc += i64::from(i.size);
                }
            }
        }
    }
    if errors.is_empty() { Ok(image) } else { Err(errors) }
}

fn define(
    labels: &mut BTreeMap<String, i64>,
    name: &str,
    value: i64,
    line: usize,
    errors: &mut Vec<Error>,
) {
    if labels.insert(name.to_string(), value).is_some() {
        errors.push(Error { line, message: format!("{name} is defined twice") });
    }
}

fn byte(v: i64) -> Result<u8, String> {
    if (-128..=255).contains(&v) { Ok(v as u8) } else { Err(format!("{v} does not fit in a byte")) }
}

#[derive(Clone, Debug)]
enum Item {
    Expr(Expr),
    Text(Vec<u8>),
}

fn data_size(items: &[Item], width: u8) -> i64 {
    items
        .iter()
        .map(|i| match i {
            Item::Expr(_) => i64::from(width),
            Item::Text(t) => t.len() as i64,
        })
        .sum()
}

fn data_bytes(
    items: &[Item],
    width: u8,
    labels: &BTreeMap<String, i64>,
    pc: i64,
) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    for item in items {
        match item {
            Item::Text(t) => out.extend_from_slice(t),
            Item::Expr(e) => {
                let v = e.eval(labels, pc)?;
                if width == 1 {
                    out.push(byte(v)?);
                } else {
                    if !(-32768..=65535).contains(&v) {
                        return Err(format!("{v} does not fit in a word"));
                    }
                    out.extend_from_slice(&(v as u16).to_le_bytes());
                }
            }
        }
    }
    Ok(out)
}

struct Line {
    label: Option<String>,
    body: Body,
}

enum Body {
    None,
    Equ(String, Expr),
    Org(Expr),
    Data(Vec<Item>, u8),
    Space(Expr, Option<Expr>),
    Instruction(Instruction),
}

/// Strips a comment, minding quotes.
fn strip_comment(text: &str) -> &str {
    let mut quote = None;
    for (i, c) in text.char_indices() {
        match (quote, c) {
            (None, '"' | '\'') => quote = Some(c),
            (Some(q), _) if c == q => quote = None,
            (None, ';') => return &text[..i],
            _ => {}
        }
    }
    text
}

fn is_name_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_' || c == '.'
}

fn scoped(name: &str, scope: &str) -> String {
    if name.starts_with('.') { format!("{scope}{name}") } else { name.to_string() }
}

fn parse_line(text: &str, scope: &mut String) -> Result<Line, String> {
    let mut rest = strip_comment(text).trim();
    let mut label = None;
    // A label: a name and a colon.
    if let Some(colon) = rest.find(':') {
        let name = rest[..colon].trim();
        if !name.is_empty()
            && name.chars().all(is_name_char)
            && !name.starts_with(|c: char| c.is_ascii_digit())
        {
            if !name.starts_with('.') {
                *scope = name.to_string();
            }
            label = Some(scoped(name, scope));
            rest = rest[colon + 1..].trim();
        }
    }
    if rest.is_empty() {
        return Ok(Line { label, body: Body::None });
    }
    let (word, operands) = match rest.find(char::is_whitespace) {
        Some(i) => (&rest[..i], rest[i..].trim()),
        None => (rest, ""),
    };
    // `name equ x` and `name = x`.
    let lower = operands.to_ascii_lowercase();
    if let Some(value) = lower.strip_prefix("equ").filter(|v| v.starts_with(char::is_whitespace)) {
        let expr = Expr::parse(&operands[operands.len() - value.len()..], scope)?;
        return Ok(Line { label, body: Body::Equ(scoped(word, scope), expr) });
    }
    if let Some(value) = operands.strip_prefix('=') {
        return Ok(Line {
            label,
            body: Body::Equ(scoped(word, scope), Expr::parse(value, scope)?),
        });
    }
    let mnemonic = word.to_ascii_lowercase();
    let args = split_operands(operands);
    let body = match mnemonic.as_str() {
        "org" => Body::Org(Expr::parse(operands, scope)?),
        "db" | "dw" => {
            let mut items = Vec::new();
            for a in &args {
                if let Some(t) = a.strip_prefix('"').and_then(|t| t.strip_suffix('"')) {
                    items.push(Item::Text(t.as_bytes().to_vec()));
                } else {
                    items.push(Item::Expr(Expr::parse(a, scope)?));
                }
            }
            Body::Data(items, if mnemonic == "db" { 1 } else { 2 })
        }
        "ds" => {
            let count = Expr::parse(args.first().ok_or("ds needs a count")?, scope)?;
            let fill = args.get(1).map(|f| Expr::parse(f, scope)).transpose()?;
            Body::Space(count, fill)
        }
        _ => Body::Instruction(Instruction::parse(&mnemonic, &args, scope)?),
    };
    Ok(Line { label, body })
}

fn split_operands(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut current = String::new();
    let mut quote = None;
    let mut depth = 0;
    for c in text.chars() {
        match (quote, c) {
            (None, '"' | '\'') => {
                quote = Some(c);
                current.push(c);
            }
            (Some(q), _) if c == q => {
                quote = None;
                current.push(c);
            }
            (None, '(') => {
                depth += 1;
                current.push(c);
            }
            (None, ')') => {
                depth -= 1;
                current.push(c);
            }
            (None, ',') if depth == 0 => out.push(std::mem::take(&mut current).trim().to_string()),
            _ => current.push(c),
        }
    }
    if !current.trim().is_empty() || !out.is_empty() {
        out.push(current.trim().to_string());
    }
    out
}

/// An operand.
#[derive(Clone, Debug)]
enum Operand {
    A,
    R(u8),
    At(u8),
    AtA,
    Imm(Expr),
    Bus,
    Port(u8),
    Psw,
    T,
    C,
    F0,
    F1,
    I,
    Tcnti,
    Cnt,
    Tcnt,
    Clk,
    Mb(u8),
    Rb(u8),
    Value(Expr),
}

impl Operand {
    fn parse(text: &str, scope: &str) -> Result<Self, String> {
        let lower = text.to_ascii_lowercase();
        Ok(match lower.as_str() {
            "a" => Self::A,
            "@a" => Self::AtA,
            "@r0" => Self::At(0),
            "@r1" => Self::At(1),
            "bus" => Self::Bus,
            "psw" => Self::Psw,
            "t" => Self::T,
            "c" => Self::C,
            "f0" => Self::F0,
            "f1" => Self::F1,
            "i" => Self::I,
            "tcnti" => Self::Tcnti,
            "cnt" => Self::Cnt,
            "tcnt" => Self::Tcnt,
            "clk" => Self::Clk,
            "mb0" => Self::Mb(0),
            "mb1" => Self::Mb(1),
            "rb0" => Self::Rb(0),
            "rb1" => Self::Rb(1),
            _ => {
                let b = lower.as_bytes();
                if b.len() == 2 && b[0] == b'r' && (b'0'..=b'7').contains(&b[1]) {
                    Self::R(b[1] - b'0')
                } else if b.len() == 2
                    && b[0] == b'p'
                    && (b'1'..=b'7').contains(&b[1])
                    && b[1] != b'3'
                {
                    Self::Port(b[1] - b'0')
                } else if let Some(v) = text.strip_prefix('#') {
                    Self::Imm(Expr::parse(v, scope)?)
                } else {
                    Self::Value(Expr::parse(text, scope)?)
                }
            }
        })
    }
}

/// How an instruction's second byte is made.
#[derive(Clone, Debug)]
enum Encoding {
    /// One byte.
    None,
    /// An immediate byte.
    Imm(Expr),
    /// A target in the same page as the second byte.
    Page(Expr),
    /// An 11-bit target, bits 8 to 10 in the opcode.
    Long(Expr),
}

#[derive(Clone, Debug)]
struct Instruction {
    opcode: u8,
    size: u8,
    encoding: Encoding,
}

impl Instruction {
    #[allow(clippy::too_many_lines)]
    fn parse(mnemonic: &str, args: &[String], scope: &str) -> Result<Self, String> {
        use Operand as O;
        let ops: Vec<Operand> =
            args.iter().map(|a| Operand::parse(a, scope)).collect::<Result<_, _>>()?;
        let one = |opcode: u8| Ok(Self { opcode, size: 1, encoding: Encoding::None });
        let imm =
            |opcode: u8, e: &Expr| Ok(Self { opcode, size: 2, encoding: Encoding::Imm(e.clone()) });
        let page = |opcode: u8, e: &Expr| {
            Ok(Self { opcode, size: 2, encoding: Encoding::Page(e.clone()) })
        };
        let long = |opcode: u8, e: &Expr| {
            Ok(Self { opcode, size: 2, encoding: Encoding::Long(e.clone()) })
        };
        // Arithmetic with A and a source: register, indirect or immediate.
        let alu = |r: u8, at: u8, im: u8| -> Result<Self, String> {
            match ops.as_slice() {
                [O::A, O::R(n)] => one(r + n),
                [O::A, O::At(n)] => one(at + n),
                [O::A, O::Imm(e)] => imm(im, e),
                _ => Err(format!("{mnemonic} takes A and a register, @R0, @R1 or #data")),
            }
        };
        let expander = |base: u8| match ops.as_slice() {
            [O::Port(p @ 4..=7), O::A] => one(base + p - 4),
            _ => Err(format!("{mnemonic} takes P4 to P7 and A")),
        };
        let bad = || Err(format!("{mnemonic} does not take these operands"));
        match mnemonic {
            "add" => alu(0x68, 0x60, 0x03),
            "addc" => alu(0x78, 0x70, 0x13),
            "anl" => match ops.as_slice() {
                [O::Bus, O::Imm(e)] => imm(0x98, e),
                [O::Port(1), O::Imm(e)] => imm(0x99, e),
                [O::Port(2), O::Imm(e)] => imm(0x9A, e),
                _ => alu(0x58, 0x50, 0x53),
            },
            "orl" => match ops.as_slice() {
                [O::Bus, O::Imm(e)] => imm(0x88, e),
                [O::Port(1), O::Imm(e)] => imm(0x89, e),
                [O::Port(2), O::Imm(e)] => imm(0x8A, e),
                _ => alu(0x48, 0x40, 0x43),
            },
            "xrl" => alu(0xD8, 0xD0, 0xD3),
            "anld" => expander(0x9C),
            "orld" => expander(0x8C),
            "call" | "jmp" => match ops.as_slice() {
                [O::Value(e)] => long(if mnemonic == "call" { 0x14 } else { 0x04 }, e),
                _ => bad(),
            },
            "clr" | "cpl" => {
                let clr = mnemonic == "clr";
                match ops.as_slice() {
                    [O::A] => one(if clr { 0x27 } else { 0x37 }),
                    [O::C] => one(if clr { 0x97 } else { 0xA7 }),
                    [O::F0] => one(if clr { 0x85 } else { 0x95 }),
                    [O::F1] => one(if clr { 0xA5 } else { 0xB5 }),
                    _ => bad(),
                }
            }
            "da" => match ops.as_slice() {
                [O::A] => one(0x57),
                _ => bad(),
            },
            "dec" => match ops.as_slice() {
                [O::A] => one(0x07),
                [O::R(n)] => one(0xC8 + n),
                _ => bad(),
            },
            "inc" => match ops.as_slice() {
                [O::A] => one(0x17),
                [O::R(n)] => one(0x18 + n),
                [O::At(n)] => one(0x10 + n),
                _ => bad(),
            },
            "dis" | "en" => {
                let en = mnemonic == "en";
                match ops.as_slice() {
                    [O::I] => one(if en { 0x05 } else { 0x15 }),
                    [O::Tcnti] => one(if en { 0x25 } else { 0x35 }),
                    _ => bad(),
                }
            }
            "djnz" => match ops.as_slice() {
                [O::R(n), O::Value(e)] => page(0xE8 + n, e),
                _ => bad(),
            },
            "ent0" => match ops.as_slice() {
                [O::Clk] => one(0x75),
                _ => bad(),
            },
            "in" => match ops.as_slice() {
                [O::A, O::Port(p @ 1..=2)] => one(0x08 + p),
                _ => bad(),
            },
            "ins" => match ops.as_slice() {
                [O::A, O::Bus] => one(0x08),
                _ => bad(),
            },
            "jb0" | "jb1" | "jb2" | "jb3" | "jb4" | "jb5" | "jb6" | "jb7" => match ops.as_slice() {
                [O::Value(e)] => page(0x12 + 0x20 * (mnemonic.as_bytes()[2] - b'0'), e),
                _ => bad(),
            },
            "jc" | "jf0" | "jf1" | "jnc" | "jni" | "jnt0" | "jnt1" | "jnz" | "jtf" | "jt0"
            | "jt1" | "jz" => {
                let opcode = match mnemonic {
                    "jc" => 0xF6,
                    "jf0" => 0xB6,
                    "jf1" => 0x76,
                    "jnc" => 0xE6,
                    "jni" => 0x86,
                    "jnt0" => 0x26,
                    "jnt1" => 0x46,
                    "jnz" => 0x96,
                    "jtf" => 0x16,
                    "jt0" => 0x36,
                    "jt1" => 0x56,
                    _ => 0xC6,
                };
                match ops.as_slice() {
                    [O::Value(e)] => page(opcode, e),
                    _ => bad(),
                }
            }
            "jmpp" => match ops.as_slice() {
                [O::AtA] => one(0xB3),
                _ => bad(),
            },
            "mov" => match ops.as_slice() {
                [O::A, O::Imm(e)] => imm(0x23, e),
                [O::A, O::Psw] => one(0xC7),
                [O::A, O::R(n)] => one(0xF8 + n),
                [O::A, O::At(n)] => one(0xF0 + n),
                [O::A, O::T] => one(0x42),
                [O::Psw, O::A] => one(0xD7),
                [O::R(n), O::A] => one(0xA8 + n),
                [O::R(n), O::Imm(e)] => imm(0xB8 + n, e),
                [O::At(n), O::A] => one(0xA0 + n),
                [O::At(n), O::Imm(e)] => imm(0xB0 + n, e),
                [O::T, O::A] => one(0x62),
                _ => bad(),
            },
            "movd" => match ops.as_slice() {
                [O::A, O::Port(p @ 4..=7)] => one(0x0C + p - 4),
                [O::Port(p @ 4..=7), O::A] => one(0x3C + p - 4),
                _ => bad(),
            },
            "movp" | "movp3" => match ops.as_slice() {
                [O::A, O::AtA] => one(if mnemonic == "movp" { 0xA3 } else { 0xE3 }),
                _ => bad(),
            },
            "movx" => match ops.as_slice() {
                [O::A, O::At(n)] => one(0x80 + n),
                [O::At(n), O::A] => one(0x90 + n),
                _ => bad(),
            },
            "nop" => one(0x00),
            "outl" => match ops.as_slice() {
                [O::Bus, O::A] => one(0x02),
                [O::Port(1), O::A] => one(0x39),
                [O::Port(2), O::A] => one(0x3A),
                _ => bad(),
            },
            "ret" => one(0x83),
            "retr" => one(0x93),
            "rl" | "rlc" | "rr" | "rrc" | "swap" => match ops.as_slice() {
                [O::A] => one(match mnemonic {
                    "rl" => 0xE7,
                    "rlc" => 0xF7,
                    "rr" => 0x77,
                    "rrc" => 0x67,
                    _ => 0x47,
                }),
                _ => bad(),
            },
            "sel" => match ops.as_slice() {
                [O::Mb(n)] => one(0xE5 + 0x10 * n),
                [O::Rb(n)] => one(0xC5 + 0x10 * n),
                _ => bad(),
            },
            "stop" => match ops.as_slice() {
                [O::Tcnt] => one(0x65),
                _ => bad(),
            },
            "strt" => match ops.as_slice() {
                [O::Cnt] => one(0x45),
                [O::T] => one(0x55),
                _ => bad(),
            },
            "xch" => match ops.as_slice() {
                [O::A, O::R(n)] => one(0x28 + n),
                [O::A, O::At(n)] => one(0x20 + n),
                _ => bad(),
            },
            "xchd" => match ops.as_slice() {
                [O::A, O::At(n)] => one(0x30 + n),
                _ => bad(),
            },
            _ => Err(format!("{mnemonic} is no instruction or directive")),
        }
    }

    fn encode(&self, labels: &BTreeMap<String, i64>, pc: i64) -> Result<Vec<u8>, String> {
        Ok(match &self.encoding {
            Encoding::None => vec![self.opcode],
            Encoding::Imm(e) => vec![self.opcode, byte(e.eval(labels, pc)?)?],
            Encoding::Page(e) => {
                let target = e.eval(labels, pc)?;
                // The page of the second byte.
                if target >> 8 != (pc + 1) >> 8 {
                    return Err(format!(
                        "${target:X} is not in the page of this jump (${:X}xx)",
                        (pc + 1) >> 8
                    ));
                }
                vec![self.opcode, target as u8]
            }
            Encoding::Long(e) => {
                let target = e.eval(labels, pc)?;
                if !(0..0x1000).contains(&target) {
                    return Err(format!("${target:X} is outside the program's 4 KB"));
                }
                vec![self.opcode | (((target >> 8) & 7) as u8) << 5, target as u8]
            }
        })
    }
}

/// An expression, kept as tokens in reverse Polish order.
#[derive(Clone, Debug)]
struct Expr(Vec<Token>);

#[derive(Clone, Debug)]
enum Token {
    Number(i64),
    Name(String),
    Here,
    Unary(char),
    Binary(&'static str),
    Call(&'static str),
}

const BINARY: [(&str, u8); 11] = [
    ("|", 1),
    ("^", 2),
    ("&", 3),
    ("<<", 4),
    (">>", 4),
    ("+", 5),
    ("-", 5),
    ("*", 6),
    ("/", 6),
    ("%", 6),
    ("", 0),
];

impl Expr {
    fn parse(text: &str, scope: &str) -> Result<Self, String> {
        let mut parser = Parser { s: text.trim().as_bytes(), at: 0, scope, out: Vec::new() };
        parser.expression(1)?;
        parser.space();
        if parser.at != parser.s.len() {
            return Err(format!("cannot read \"{}\"", text.trim()));
        }
        Ok(Self(parser.out))
    }

    fn eval(&self, labels: &BTreeMap<String, i64>, here: i64) -> Result<i64, String> {
        let mut stack: Vec<i64> = Vec::new();
        for t in &self.0 {
            let v = match t {
                Token::Number(n) => *n,
                Token::Here => here,
                Token::Name(n) => *labels.get(n).ok_or_else(|| format!("{n} is not defined"))?,
                Token::Unary(op) => {
                    let a = stack.pop().ok_or("bad expression")?;
                    if *op == '-' { -a } else { !a }
                }
                Token::Call(f) => {
                    let a = stack.pop().ok_or("bad expression")?;
                    if *f == "low" { a & 0xFF } else { (a >> 8) & 0xFF }
                }
                Token::Binary(op) => {
                    let b = stack.pop().ok_or("bad expression")?;
                    let a = stack.pop().ok_or("bad expression")?;
                    match *op {
                        "|" => a | b,
                        "^" => a ^ b,
                        "&" => a & b,
                        "<<" => a << b,
                        ">>" => a >> b,
                        "+" => a + b,
                        "-" => a - b,
                        "*" => a * b,
                        "/" | "%" if b == 0 => return Err("division by 0".into()),
                        "/" => a / b,
                        _ => a % b,
                    }
                }
            };
            stack.push(v);
        }
        stack.pop().ok_or_else(|| "an empty expression".to_string())
    }
}

struct Parser<'a> {
    s: &'a [u8],
    at: usize,
    scope: &'a str,
    out: Vec<Token>,
}

impl Parser<'_> {
    fn space(&mut self) {
        while self.at < self.s.len() && self.s[self.at].is_ascii_whitespace() {
            self.at += 1;
        }
    }

    fn operator(&mut self) -> Option<(&'static str, u8)> {
        self.space();
        BINARY
            .iter()
            .find(|(op, _)| !op.is_empty() && self.s[self.at..].starts_with(op.as_bytes()))
            .copied()
    }

    /// Precedence climbing.
    fn expression(&mut self, min: u8) -> Result<(), String> {
        self.unary()?;
        while let Some((op, prec)) = self.operator() {
            if prec < min {
                break;
            }
            self.at += op.len();
            self.expression(prec + 1)?;
            self.out.push(Token::Binary(op));
        }
        Ok(())
    }

    fn unary(&mut self) -> Result<(), String> {
        self.space();
        let Some(&c) = self.s.get(self.at) else { return Err("an expression is missing".into()) };
        match c {
            b'-' | b'~' => {
                self.at += 1;
                self.unary()?;
                self.out.push(Token::Unary(c as char));
            }
            b'+' => {
                self.at += 1;
                self.unary()?;
            }
            b'(' => {
                self.at += 1;
                self.expression(1)?;
                self.space();
                if self.s.get(self.at) != Some(&b')') {
                    return Err("a ) is missing".into());
                }
                self.at += 1;
            }
            b'\'' => {
                let ch = *self.s.get(self.at + 1).ok_or("a character is missing")?;
                if self.s.get(self.at + 2) != Some(&b'\'') {
                    return Err("a ' is missing".into());
                }
                self.at += 3;
                self.out.push(Token::Number(i64::from(ch)));
            }
            b'$' if !self.s.get(self.at + 1).is_some_and(u8::is_ascii_hexdigit) => {
                self.at += 1;
                self.out.push(Token::Here);
            }
            _ => self.atom()?,
        }
        Ok(())
    }

    fn atom(&mut self) -> Result<(), String> {
        let start = self.at;
        while self.at < self.s.len()
            && (self.s[self.at].is_ascii_alphanumeric() || b"_.$%".contains(&self.s[self.at]))
        {
            // `%` is binary only at the start.
            if self.s[self.at] == b'%' && self.at != start {
                break;
            }
            self.at += 1;
        }
        let word = std::str::from_utf8(&self.s[start..self.at]).map_err(|e| e.to_string())?;
        if word.is_empty() {
            return Err(format!("cannot read \"{}\"", String::from_utf8_lossy(&self.s[start..])));
        }
        let lower = word.to_ascii_lowercase();
        if lower == "low" || lower == "high" {
            self.space();
            if self.s.get(self.at) == Some(&b'(') {
                self.unary()?;
                self.out.push(Token::Call(if lower == "low" { "low" } else { "high" }));
                return Ok(());
            }
        }
        let number = if let Some(h) = lower.strip_prefix('$').or_else(|| lower.strip_prefix("0x")) {
            Some(i64::from_str_radix(h, 16))
        } else if let Some(b) = lower.strip_prefix('%').or_else(|| lower.strip_prefix("0b")) {
            Some(i64::from_str_radix(b, 2))
        } else if lower.starts_with(|c: char| c.is_ascii_digit()) {
            Some(match lower.strip_suffix('h') {
                Some(h) => i64::from_str_radix(h, 16),
                None => lower.parse(),
            })
        } else {
            None
        };
        match number {
            Some(Ok(n)) => self.out.push(Token::Number(n)),
            Some(Err(_)) => return Err(format!("{word} is not a number")),
            None => self.out.push(Token::Name(scoped(word, self.scope))),
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn org_can_use_a_constant_defined_before_it() {
        let image = super::assemble("BACK equ $00F\n        org BACK + 1\n        ret\n").unwrap();
        assert_eq!(image.bytes[0x10], 0x83);
        assert!(image.written[0x10]);
    }

    use super::assemble;

    #[test]
    fn every_form_assembles() {
        let image = assemble(
            "
            org 0
            add a,r3
            addc a,@r1
            anl p1,#$F7
            orl bus,#1
            xrl a,#'A'
            call $2C3
            jmp done
            movx @r0,a
            mov a,psw
            mov @r1,#low($1234)
            movd p5,a
            jb7 $
            sel rb1
            strt cnt
            in a,p2
            db 1, \"AB\"
            dw $1234
            ds 2, $FF
        done: ret
        ",
        )
        .unwrap();
        assert_eq!(
            image.bytes,
            [
                0x6B, 0x71, 0x99, 0xF7, 0x88, 0x01, 0xD3, 0x41, 0x54, 0xC3, 0x04, 0x1D, 0x90, 0xC7,
                0xB1, 0x34, 0x3D, 0xF2, 0x11, 0xD5, 0x45, 0x0A, 0x01, 0x41, 0x42, 0x34, 0x12, 0xFF,
                0xFF, 0x83
            ]
        );
    }

    #[test]
    fn a_jump_to_another_page_is_refused() {
        let errors = assemble("org $FE\njz $180").unwrap_err();
        assert_eq!(errors[0].line, 2);
        // At $FF the second byte is on the next page.
        assert!(assemble("org $FF\njz $180").is_ok());
    }

    #[test]
    fn constants_and_local_labels() {
        let image = assemble("x equ y+1\ny = 2\na:\n.l: jmp .l\nb:\n.l: jmp .l\nmov a,#x").unwrap();
        assert_eq!(image.labels["x"], 3);
        assert_eq!(image.bytes, [0x04, 0x00, 0x04, 0x02, 0x23, 0x03]);
    }
}
