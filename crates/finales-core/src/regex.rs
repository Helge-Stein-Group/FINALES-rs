//! A small regular-expression engine.
//!
//! JSON Schema `pattern`, form field patterns and the FEEL `matches()`
//! function all need regular expressions, and the standard library has none.
//! This covers the ECMA-262 subset that JSON Schema recommends: literals,
//! `.`, character classes, `\d \w \s` (and negations), anchors, groups,
//! alternation, greedy and lazy quantifiers, and lookahead. Back-references
//! and flags are not supported.
//!
//! A pattern is compiled to a small program and run by simulating all
//! alternatives side by side (a Pike machine), so the time is bounded by
//! pattern size times text length and the memory by the pattern size; there
//! is no recursion over the text. On top of that every top-level call
//! (`is_match`, `replace_all`, `split`) has one step budget, so that a
//! hostile pattern or text cannot pin a server thread.
//!
//! Whether a text matches is exactly what a backtracking engine would say.
//! Which part of the text matches (it matters to `replace_all` and `split`
//! only) follows the same preferences, first alternative first and greedy
//! before lazy, with one known exception: a lazy quantifier that can match
//! nothing inside another quantifier, as in `(a*?)+`, may give a shorter
//! match than ECMA-262 prescribes.
//!
//! Limits: a pattern has at most [`MAX_PATTERN_CHARS`] characters, a counted
//! quantifier goes up to 1000, groups nest at most 64 deep, and the compiled
//! program has at most [`MAX_PROGRAM`] instructions (counted quantifiers are
//! expanded, so `(a{1000}){1000}` is refused).

use std::fmt;

#[derive(Clone, Debug, PartialEq)]
pub struct RegexError(pub String);

impl fmt::Display for RegexError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "regular expression: {}", self.0)
    }
}

impl std::error::Error for RegexError {}

#[derive(Clone, Debug)]
enum ClassItem {
    Char(char),
    Range(char, char),
    Digit(bool),
    Word(bool),
    Space(bool),
}

#[derive(Clone, Debug)]
enum Node {
    Char(char),
    Any,
    Class { negated: bool, items: Vec<ClassItem> },
    Start,
    End,
    WordBoundary(bool),
    Concat(Vec<Node>),
    Alt(Vec<Node>),
    Repeat { node: Box<Node>, min: u32, max: Option<u32>, greedy: bool },
    Look { node: Box<Node>, negative: bool },
}

/// One instruction of a compiled pattern. Targets are instruction indexes.
#[derive(Clone, Debug)]
enum Inst {
    Char(char),
    Any,
    Class {
        negated: bool,
        items: Vec<ClassItem>,
    },
    Start,
    End,
    WordBoundary(bool),
    /// Try the first target, then the second.
    Split(usize, usize),
    Jump(usize),
    /// A lookahead: its body follows and ends in `Accept` just before `next`.
    Look {
        negative: bool,
        next: usize,
    },
    /// The start of an optional iteration of a quantifier ...
    Enter,
    /// ... and its end, naming the `Enter` it belongs to. An iteration that
    /// got from one to the other without consuming a character is dropped,
    /// as ECMA-262 says: the alternatives inside the iteration that do
    /// consume something are preferred to an empty pass.
    Progress(usize),
    Accept,
}

#[derive(Clone, Debug)]
pub struct Regex {
    program: Vec<Inst>,
}

/// The longest pattern that is accepted, in characters.
pub const MAX_PATTERN_CHARS: usize = 4096;
/// The largest compiled program, in instructions.
pub const MAX_PROGRAM: usize = 50_000;
/// Steps a top-level call may take before the text is looked at ...
const STEP_LIMIT: usize = 1_000_000;
/// ... plus this many per byte of text, so that a long text can be scanned
/// with a simple pattern while the total stays linear in the input.
const STEPS_PER_BYTE: usize = 16;
const MAX_REPEAT: u32 = 1000;

fn too_expensive() -> RegexError {
    RegexError("pattern is too expensive to evaluate on this input".into())
}

/// The step budget of a top-level call on `text`.
pub fn default_steps(text: &str) -> usize {
    STEP_LIMIT.saturating_add(text.len().saturating_mul(STEPS_PER_BYTE))
}

fn spend(steps: &mut usize, cost: usize) -> Result<(), RegexError> {
    *steps = steps.checked_sub(cost).ok_or_else(too_expensive)?;
    Ok(())
}

impl Regex {
    pub fn new(pattern: &str) -> Result<Regex, RegexError> {
        if pattern.len() > MAX_PATTERN_CHARS && pattern.chars().count() > MAX_PATTERN_CHARS {
            return Err(RegexError(format!("pattern is longer than {MAX_PATTERN_CHARS} characters")));
        }
        let chars: Vec<char> = pattern.chars().collect();
        let mut p = Parser { chars: &chars, pos: 0, depth: 0 };
        let root = p.alternation()?;
        if p.pos != chars.len() {
            return Err(RegexError(format!("unexpected ')' at position {}", p.pos)));
        }
        let mut program = Vec::new();
        compile(&root, &mut program)?;
        emit(&mut program, Inst::Accept)?;
        Ok(Regex { program })
    }

    /// The size of the compiled pattern, in instructions. Compiling costs
    /// time in proportion; a caller that compiles patterns on behalf of a
    /// user can charge for it.
    pub fn size(&self) -> usize {
        self.program.len()
    }

    /// True if the pattern matches anywhere in `text`.
    pub fn is_match(&self, text: &str) -> Result<bool, RegexError> {
        self.is_match_within(text, &mut default_steps(text))
    }

    /// As [`Regex::is_match`], drawing on the caller's step budget. A caller
    /// that evaluates many patterns for one request passes the same budget
    /// to all of them.
    pub fn is_match_within(&self, text: &str, steps: &mut usize) -> Result<bool, RegexError> {
        Ok(self.find_in(text, 0, steps)?.is_some())
    }

    /// Finds the leftmost match at or after byte offset `from`, as a byte
    /// range.
    fn find_in(&self, text: &str, from: usize, steps: &mut usize) -> Result<Option<(usize, usize)>, RegexError> {
        run(&self.program, 0, self.program.len(), text, from, false, steps)
    }

    /// Replaces every non-overlapping match with `replacement` (inserted
    /// literally; group references are not expanded).
    pub fn replace_all(&self, text: &str, replacement: &str) -> Result<String, RegexError> {
        self.replace_all_within(text, replacement, &mut default_steps(text), usize::MAX)
    }

    /// As [`Regex::replace_all`], drawing on the caller's step budget and
    /// failing when the result would be longer than `max_len` bytes.
    pub fn replace_all_within(
        &self,
        text: &str,
        replacement: &str,
        steps: &mut usize,
        max_len: usize,
    ) -> Result<String, RegexError> {
        let too_long = || RegexError("the result of the replacement is too long".into());
        let mut out = String::new();
        let mut pos = 0;
        while pos <= text.len() {
            // Every search costs at least one step, whatever it finds.
            spend(steps, 1)?;
            match self.find_in(text, pos, steps)? {
                Some((s, e)) => {
                    if out.len() + (s - pos) + replacement.len() > max_len {
                        return Err(too_long());
                    }
                    out.push_str(&text[pos..s]);
                    out.push_str(replacement);
                    if e == s {
                        // Empty match: copy one char to make progress.
                        match text[s..].chars().next() {
                            Some(c) => {
                                out.push(c);
                                pos = s + c.len_utf8();
                            }
                            None => break,
                        }
                    } else {
                        pos = e;
                    }
                }
                None => {
                    out.push_str(&text[pos..]);
                    break;
                }
            }
        }
        if out.len() > max_len {
            return Err(too_long());
        }
        Ok(out)
    }

    /// Splits `text` around matches of the pattern.
    pub fn split(&self, text: &str) -> Result<Vec<String>, RegexError> {
        self.split_within(text, &mut default_steps(text), usize::MAX)
    }

    /// As [`Regex::split`], drawing on the caller's step budget and failing
    /// when there would be more than `max_parts` pieces.
    pub fn split_within(&self, text: &str, steps: &mut usize, max_parts: usize) -> Result<Vec<String>, RegexError> {
        let mut parts = Vec::new();
        let mut piece_start = 0;
        let mut pos = 0;
        while pos <= text.len() {
            spend(steps, 1)?;
            match self.find_in(text, pos, steps)? {
                Some((s, e)) if e > s => {
                    if parts.len() + 1 >= max_parts {
                        return Err(RegexError("the text splits into too many pieces".into()));
                    }
                    parts.push(text[piece_start..s].to_string());
                    piece_start = e;
                    pos = e;
                }
                Some((s, _)) => match text[s..].chars().next() {
                    Some(c) => pos = s + c.len_utf8(),
                    None => break,
                },
                None => break,
            }
        }
        parts.push(text[piece_start..].to_string());
        Ok(parts)
    }
}

// --------------------------------------------------------------- compiler

fn emit(program: &mut Vec<Inst>, inst: Inst) -> Result<usize, RegexError> {
    if program.len() >= MAX_PROGRAM {
        return Err(RegexError("pattern is too large once its quantifiers are expanded".into()));
    }
    program.push(inst);
    Ok(program.len() - 1)
}

/// True if `node` can match without consuming a character.
fn nullable(node: &Node) -> bool {
    match node {
        Node::Char(_) | Node::Any | Node::Class { .. } => false,
        Node::Start | Node::End | Node::WordBoundary(_) | Node::Look { .. } => true,
        Node::Concat(items) => items.iter().all(nullable),
        Node::Alt(branches) => branches.iter().any(nullable),
        Node::Repeat { node, min, .. } => *min == 0 || nullable(node),
    }
}

/// Appends the instructions for `node`. Recursion follows the nesting of
/// the pattern, which the parser limits.
fn compile(node: &Node, program: &mut Vec<Inst>) -> Result<(), RegexError> {
    let simple = match node {
        Node::Char(c) => Some(Inst::Char(*c)),
        Node::Any => Some(Inst::Any),
        Node::Class { negated, items } => Some(Inst::Class { negated: *negated, items: items.clone() }),
        Node::Start => Some(Inst::Start),
        Node::End => Some(Inst::End),
        Node::WordBoundary(want) => Some(Inst::WordBoundary(*want)),
        _ => None,
    };
    if let Some(inst) = simple {
        emit(program, inst)?;
        return Ok(());
    }
    match node {
        Node::Char(_) | Node::Any | Node::Class { .. } | Node::Start | Node::End | Node::WordBoundary(_) => {}
        Node::Concat(items) => {
            for item in items {
                compile(item, program)?;
            }
        }
        Node::Alt(branches) => {
            // split b1, L2; b1; jump end; L2: split b2, L3; ... ; bn; end:
            let mut jumps = Vec::new();
            for (i, branch) in branches.iter().enumerate() {
                if i + 1 < branches.len() {
                    let split = emit(program, Inst::Split(0, 0))?;
                    compile(branch, program)?;
                    jumps.push(emit(program, Inst::Jump(0))?);
                    program[split] = Inst::Split(split + 1, program.len());
                } else {
                    compile(branch, program)?;
                }
            }
            let end = program.len();
            for jump in jumps {
                program[jump] = Inst::Jump(end);
            }
        }
        Node::Repeat { node, min, max, greedy } => {
            let fork = |body: usize, out: usize| if *greedy { Inst::Split(body, out) } else { Inst::Split(out, body) };
            for _ in 0..*min {
                compile(node, program)?;
            }
            // Only a body that can match the empty string needs the check.
            let guard = nullable(node);
            let iteration = |program: &mut Vec<Inst>| -> Result<(), RegexError> {
                if guard {
                    let enter = emit(program, Inst::Enter)?;
                    compile(node, program)?;
                    emit(program, Inst::Progress(enter))?;
                } else {
                    compile(node, program)?;
                }
                Ok(())
            };
            match max {
                None => {
                    // L: split body, out; body; jump L; out:
                    let split = emit(program, Inst::Split(0, 0))?;
                    iteration(program)?;
                    emit(program, Inst::Jump(split))?;
                    program[split] = fork(split + 1, program.len());
                }
                Some(max) => {
                    // (max - min) optional copies, each of which may leave.
                    let mut splits = Vec::new();
                    for _ in *min..*max {
                        splits.push(emit(program, Inst::Split(0, 0))?);
                        iteration(program)?;
                    }
                    let out = program.len();
                    for split in splits {
                        program[split] = fork(split + 1, out);
                    }
                }
            }
        }
        Node::Look { node, negative } => {
            let look = emit(program, Inst::Look { negative: *negative, next: 0 })?;
            compile(node, program)?;
            emit(program, Inst::Accept)?;
            program[look] = Inst::Look { negative: *negative, next: program.len() };
        }
    }
    Ok(())
}

// ----------------------------------------------------------------- parser

struct Parser<'a> {
    chars: &'a [char],
    pos: usize,
    depth: usize,
}

impl Parser<'_> {
    fn peek(&self) -> Option<char> {
        self.chars.get(self.pos).copied()
    }

    fn eat(&mut self, c: char) -> bool {
        if self.peek() == Some(c) {
            self.pos += 1;
            true
        } else {
            false
        }
    }

    fn alternation(&mut self) -> Result<Node, RegexError> {
        let mut branches = vec![self.concat()?];
        while self.eat('|') {
            branches.push(self.concat()?);
        }
        Ok(if branches.len() == 1 { branches.remove(0) } else { Node::Alt(branches) })
    }

    fn concat(&mut self) -> Result<Node, RegexError> {
        let mut items = Vec::new();
        while let Some(c) = self.peek() {
            if c == '|' || c == ')' {
                break;
            }
            let atom = self.atom()?;
            items.push(self.quantified(atom)?);
        }
        Ok(Node::Concat(items))
    }

    fn quantified(&mut self, atom: Node) -> Result<Node, RegexError> {
        let (min, max) = match self.peek() {
            Some('*') => {
                self.pos += 1;
                (0, None)
            }
            Some('+') => {
                self.pos += 1;
                (1, None)
            }
            Some('?') => {
                self.pos += 1;
                (0, Some(1))
            }
            Some('{') => match self.braces() {
                Some(bounds) => bounds,
                None => return Ok(atom), // a literal '{'
            },
            _ => return Ok(atom),
        };
        if let Some(m) = max {
            if m < min {
                return Err(RegexError("quantifier range is out of order".into()));
            }
        }
        if min > MAX_REPEAT || max.is_some_and(|m| m > MAX_REPEAT) {
            return Err(RegexError(format!("quantifier exceeds the limit of {MAX_REPEAT}")));
        }
        if matches!(atom, Node::Start | Node::End | Node::WordBoundary(_)) {
            return Err(RegexError("nothing to repeat".into()));
        }
        let greedy = !self.eat('?');
        Ok(Node::Repeat { node: Box::new(atom), min, max, greedy })
    }

    /// Parses `{n}`, `{n,}` or `{n,m}` and consumes it. Returns `None`
    /// without consuming anything if the braces are not a quantifier.
    fn braces(&mut self) -> Option<(u32, Option<u32>)> {
        let save = self.pos;
        self.pos += 1;
        let min = self.integer();
        let result = match (min, self.peek()) {
            (Some(n), Some('}')) => Some((n, Some(n))),
            (Some(n), Some(',')) => {
                self.pos += 1;
                match (self.integer(), self.peek()) {
                    (max, Some('}')) => Some((n, max)),
                    _ => None,
                }
            }
            _ => None,
        };
        match result {
            Some(r) => {
                self.pos += 1; // closing brace
                Some(r)
            }
            None => {
                self.pos = save;
                None
            }
        }
    }

    fn integer(&mut self) -> Option<u32> {
        let start = self.pos;
        while matches!(self.peek(), Some('0'..='9')) {
            self.pos += 1;
        }
        if start == self.pos {
            return None;
        }
        self.chars[start..self.pos].iter().collect::<String>().parse().ok().or(Some(u32::MAX))
    }

    fn atom(&mut self) -> Result<Node, RegexError> {
        let c = self.peek().ok_or_else(|| RegexError("unexpected end of pattern".into()))?;
        self.pos += 1;
        match c {
            '.' => Ok(Node::Any),
            '^' => Ok(Node::Start),
            '$' => Ok(Node::End),
            '(' => self.group(),
            '[' => self.class(),
            '*' | '+' | '?' => Err(RegexError("nothing to repeat".into())),
            '{' => {
                self.pos -= 1;
                if self.braces().is_some() {
                    Err(RegexError("nothing to repeat".into()))
                } else {
                    self.pos += 1;
                    Ok(Node::Char('{'))
                }
            }
            '\\' => self.escape(),
            other => Ok(Node::Char(other)),
        }
    }

    fn group(&mut self) -> Result<Node, RegexError> {
        self.depth += 1;
        if self.depth > 64 {
            return Err(RegexError("groups are nested too deeply".into()));
        }
        let mut look = None;
        if self.eat('?') {
            match self.peek() {
                Some(':') => self.pos += 1,
                Some('=') => {
                    self.pos += 1;
                    look = Some(false);
                }
                Some('!') => {
                    self.pos += 1;
                    look = Some(true);
                }
                _ => return Err(RegexError("unsupported group syntax".into())),
            }
        }
        let inner = self.alternation()?;
        if !self.eat(')') {
            return Err(RegexError("missing ')'".into()));
        }
        self.depth -= 1;
        Ok(match look {
            Some(negative) => Node::Look { node: Box::new(inner), negative },
            None => inner,
        })
    }

    fn escape(&mut self) -> Result<Node, RegexError> {
        let c = self.peek().ok_or_else(|| RegexError("pattern ends with '\\'".into()))?;
        self.pos += 1;
        Ok(match c {
            'd' => Node::Class { negated: false, items: vec![ClassItem::Digit(false)] },
            'D' => Node::Class { negated: false, items: vec![ClassItem::Digit(true)] },
            'w' => Node::Class { negated: false, items: vec![ClassItem::Word(false)] },
            'W' => Node::Class { negated: false, items: vec![ClassItem::Word(true)] },
            's' => Node::Class { negated: false, items: vec![ClassItem::Space(false)] },
            'S' => Node::Class { negated: false, items: vec![ClassItem::Space(true)] },
            'b' => Node::WordBoundary(true),
            'B' => Node::WordBoundary(false),
            '1'..='9' => return Err(RegexError("back-references are not supported".into())),
            other => Node::Char(self.escaped_char(other)?),
        })
    }

    fn escaped_char(&mut self, c: char) -> Result<char, RegexError> {
        Ok(match c {
            'n' => '\n',
            'r' => '\r',
            't' => '\t',
            'f' => '\u{0c}',
            'v' => '\u{0b}',
            '0' => '\0',
            'x' => self.hex(2)?,
            'u' => self.hex(4)?,
            other => other,
        })
    }

    fn hex(&mut self, digits: usize) -> Result<char, RegexError> {
        let end = self.pos + digits;
        let text: String = self.chars.get(self.pos..end).unwrap_or(&[]).iter().collect();
        let code = u32::from_str_radix(&text, 16)
            .ok()
            .filter(|_| text.len() == digits)
            .ok_or_else(|| RegexError("invalid hexadecimal escape".into()))?;
        self.pos = end;
        char::from_u32(code).ok_or_else(|| RegexError("invalid character escape".into()))
    }

    fn class(&mut self) -> Result<Node, RegexError> {
        let negated = self.eat('^');
        let mut items = Vec::new();
        let mut first = true;
        loop {
            let c = self.peek().ok_or_else(|| RegexError("missing ']'".into()))?;
            self.pos += 1;
            if c == ']' && !first {
                break;
            }
            first = false;
            let lo = if c == '\\' {
                let e = self.peek().ok_or_else(|| RegexError("pattern ends with '\\'".into()))?;
                self.pos += 1;
                match e {
                    'd' => {
                        items.push(ClassItem::Digit(false));
                        continue;
                    }
                    'D' => {
                        items.push(ClassItem::Digit(true));
                        continue;
                    }
                    'w' => {
                        items.push(ClassItem::Word(false));
                        continue;
                    }
                    'W' => {
                        items.push(ClassItem::Word(true));
                        continue;
                    }
                    's' => {
                        items.push(ClassItem::Space(false));
                        continue;
                    }
                    'S' => {
                        items.push(ClassItem::Space(true));
                        continue;
                    }
                    'b' => '\u{08}',
                    other => self.escaped_char(other)?,
                }
            } else {
                c
            };
            // A range needs "-x" where x is not the closing bracket.
            if self.peek() == Some('-') && !matches!(self.chars.get(self.pos + 1), Some(']') | None) {
                self.pos += 1;
                let mut hi = self.peek().ok_or_else(|| RegexError("missing ']'".into()))?;
                self.pos += 1;
                if hi == '\\' {
                    let e = self.peek().ok_or_else(|| RegexError("pattern ends with '\\'".into()))?;
                    self.pos += 1;
                    hi = self.escaped_char(e)?;
                }
                if hi < lo {
                    return Err(RegexError("character range is out of order".into()));
                }
                items.push(ClassItem::Range(lo, hi));
            } else {
                items.push(ClassItem::Char(lo));
            }
        }
        Ok(Node::Class { negated, items })
    }
}

// ---------------------------------------------------------------- matcher

fn is_word(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}

fn class_matches(items: &[ClassItem], c: char) -> bool {
    items.iter().any(|item| match item {
        ClassItem::Char(x) => *x == c,
        ClassItem::Range(lo, hi) => (*lo..=*hi).contains(&c),
        ClassItem::Digit(neg) => c.is_ascii_digit() != *neg,
        ClassItem::Word(neg) => is_word(c) != *neg,
        ClassItem::Space(neg) => c.is_whitespace() != *neg,
    })
}

/// The characters around a position: what `\b` and the anchors look at.
fn word_before(text: &str, pos: usize) -> bool {
    text[..pos].chars().next_back().is_some_and(is_word)
}

fn word_after(text: &str, pos: usize) -> bool {
    text[pos..].chars().next().is_some_and(is_word)
}

/// One simulation: the instructions `lo..hi` of a program run over `text`.
struct Machine<'a> {
    program: &'a [Inst],
    lo: usize,
    text: &'a str,
    /// Per instruction, the generation in which it was last added to a
    /// thread list; this is what keeps the lists free of duplicates.
    mark: Vec<u64>,
    /// Per `Enter` instruction, the walk (one call of `add`) that last
    /// passed it.
    entered: Vec<u64>,
    walk: u64,
    stack: Vec<usize>,
}

/// A thread: the instruction it waits at and where its match began.
type Thread = (usize, usize);

impl Machine<'_> {
    /// Adds the thread starting at `pc` to `list`, following everything
    /// that consumes no character. An explicit stack keeps the order of
    /// preference: what is pushed last is tried first.
    fn add(
        &mut self,
        list: &mut Vec<Thread>,
        pc: usize,
        start: usize,
        pos: usize,
        generation: u64,
        steps: &mut usize,
    ) -> Result<(), RegexError> {
        self.walk += 1;
        self.stack.push(pc);
        while let Some(pc) = self.stack.pop() {
            if self.mark[pc - self.lo] == generation {
                continue;
            }
            self.mark[pc - self.lo] = generation;
            spend(steps, 1)?;
            match &self.program[pc] {
                Inst::Jump(to) => self.stack.push(*to),
                Inst::Split(first, second) => {
                    self.stack.push(*second);
                    self.stack.push(*first);
                }
                Inst::Start => {
                    if pos == 0 {
                        self.stack.push(pc + 1);
                    }
                }
                Inst::End => {
                    if pos == self.text.len() {
                        self.stack.push(pc + 1);
                    }
                }
                Inst::WordBoundary(want) => {
                    if (word_before(self.text, pos) != word_after(self.text, pos)) == *want {
                        self.stack.push(pc + 1);
                    }
                }
                Inst::Look { negative, next } => {
                    // The body is a program of its own, anchored here. The
                    // nesting of lookaheads is limited by the parser.
                    let found = run(self.program, pc + 1, *next, self.text, pos, true, steps)?.is_some();
                    if found != *negative {
                        self.stack.push(*next);
                    }
                }
                Inst::Enter => {
                    self.entered[pc - self.lo] = self.walk;
                    self.stack.push(pc + 1);
                }
                Inst::Progress(enter) => {
                    if self.entered[*enter - self.lo] == self.walk {
                        // Entered and left at this very position. A thread
                        // that did consume something may still pass here.
                        self.mark[pc - self.lo] = 0;
                    } else {
                        self.stack.push(pc + 1);
                    }
                }
                Inst::Char(_) | Inst::Any | Inst::Class { .. } | Inst::Accept => list.push((pc, start)),
            }
        }
        Ok(())
    }
}

/// Runs the instructions `lo..hi` over `text` from byte offset `from` and
/// returns the match a backtracking engine would find first: the leftmost
/// start, and for that start the end that the order of alternatives and the
/// greediness of quantifiers prefer. `anchored` allows a match at `from`
/// only.
fn run(
    program: &[Inst],
    lo: usize,
    hi: usize,
    text: &str,
    from: usize,
    anchored: bool,
    steps: &mut usize,
) -> Result<Option<(usize, usize)>, RegexError> {
    let size = hi - lo;
    // Setting up costs time in proportion to the program.
    spend(steps, 1 + size / 4)?;
    let mut machine =
        Machine { program, lo, text, mark: vec![0; size], entered: vec![0; size], walk: 0, stack: Vec::new() };
    let mut current: Vec<Thread> = Vec::new();
    let mut next: Vec<Thread> = Vec::new();
    let mut matched = None;
    let mut generation = 1;
    let mut pos = from;
    loop {
        // A new attempt starts here unless a match is already under way; it
        // ranks below every thread that started earlier.
        if matched.is_none() && (!anchored || pos == from) {
            machine.add(&mut current, lo, pos, pos, generation, steps)?;
        }
        if current.is_empty() && (anchored || matched.is_some()) {
            break;
        }
        let c = text[pos..].chars().next();
        let after = pos + c.map_or(0, char::len_utf8);
        generation += 1;
        for &(pc, start) in &current {
            let consumed = match &program[pc] {
                Inst::Char(x) => {
                    spend(steps, 1)?;
                    c == Some(*x)
                }
                Inst::Any => {
                    spend(steps, 1)?;
                    c.is_some_and(|c| c != '\n')
                }
                Inst::Class { negated, items } => {
                    // A class costs what it takes to scan its items.
                    spend(steps, 1 + items.len())?;
                    c.is_some_and(|c| class_matches(items, c) != *negated)
                }
                Inst::Accept => {
                    // Threads further down the list are less preferred.
                    matched = Some((start, pos));
                    break;
                }
                _ => false,
            };
            if consumed {
                machine.add(&mut next, pc + 1, start, after, generation, steps)?;
            }
        }
        if c.is_none() {
            break;
        }
        pos = after;
        std::mem::swap(&mut current, &mut next);
        next.clear();
    }
    Ok(matched)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn m(pattern: &str, text: &str) -> bool {
        Regex::new(pattern).unwrap().is_match(text).unwrap()
    }

    #[test]
    fn literals_classes_and_anchors() {
        assert!(m("abc", "xxabcxx"));
        assert!(!m("^abc$", "xabc"));
        assert!(m("^[A-Z]{14}-[A-Z]{10}-[A-Z]$", "AXPLOJNSKRXQPA-UHFFFAOYSA-N"));
        assert!(!m("^[A-Z]{14}-[A-Z]{10}-[A-Z]$", "AXPLOJNSKRXQPA-UHFFFAOYSA-NN"));
        assert!(m(r"^\d+(\.\d+)?$", "298.15"));
        assert!(!m(r"^\d+(\.\d+)?$", "298."));
        assert!(m(r"^[^@\s]+@[^@\s]+\.[a-z]{2,}$", "ada@example.org"));
        assert!(m("[]a]", "]"));
        assert!(m("[a-]", "-"));
        assert!(m(r"a\.b", "a.b"));
        assert!(!m(r"a\.b", "axb"));
    }

    #[test]
    fn quantifiers_alternation_and_lookahead() {
        assert!(m("^(ab|cd)+$", "abcdab"));
        assert!(!m("^(ab|cd)+$", "abc"));
        assert!(m("^a{2,3}$", "aaa"));
        assert!(!m("^a{2,3}$", "aaaa"));
        assert!(m("^a{2}$", "aa"));
        assert!(m("^a{2,}$", "aaaaa"));
        assert!(m("^x{$", "x{"));
        assert!(m("^<.+?>$", "<a>"));
        assert!(m(r"^(?=.*\d)(?=.*[a-z]).{6,}$", "abc123"));
        assert!(!m(r"^(?=.*\d)(?=.*[a-z]).{6,}$", "abcdef"));
        assert!(m(r"^(?!tmp_)\w+$", "sample_1"));
        assert!(!m(r"^(?!tmp_)\w+$", "tmp_1"));
        assert!(m(r"\bcell\b", "one cell here"));
        assert!(!m(r"\bcell\b", "cells"));
        assert!(m("^(a*)*$", "aaaa"));
        assert!(m("^$", ""));
    }

    #[test]
    fn invalid_patterns_are_rejected() {
        for bad in ["(", "[a", "a**", "*a", r"\1", "a{3,2}", "(?<n>a)", "a{2000}"] {
            assert!(Regex::new(bad).is_err(), "should reject {bad:?}");
        }
    }

    #[test]
    fn catastrophic_patterns_are_answered_without_hanging() {
        // A backtracking engine needs 2^40 steps for this one; it used to
        // run into the step budget. The simulation simply answers.
        let re = Regex::new("^(a+)+$").unwrap();
        let text = "a".repeat(40) + "b";
        assert_eq!(re.is_match(&text), Ok(false));
        assert_eq!(re.is_match(&"a".repeat(40)), Ok(true));
        assert_eq!(Regex::new("^(a|a)*$").unwrap().is_match(&("a".repeat(60) + "b")), Ok(false));
        assert_eq!(Regex::new("^(a*)*b$").unwrap().is_match(&"a".repeat(5000)), Ok(false));
    }

    #[test]
    fn long_texts_do_not_grow_the_stack() {
        // The recursive matcher overflowed the stack at about 20,000
        // characters, which ends the process. Fifty times that:
        let million = "a".repeat(1_000_000);
        assert_eq!(Regex::new("^a*$").unwrap().is_match(&million), Ok(true));
        assert_eq!(Regex::new("^a*$").unwrap().is_match(&(million.clone() + "b")), Ok(false));
        assert_eq!(Regex::new("^(a|b)+$").unwrap().is_match(&million), Ok(true));
        assert_eq!(Regex::new("^.*b$").unwrap().is_match(&million), Ok(false));
        assert_eq!(Regex::new("b").unwrap().is_match(&million), Ok(false));
        assert_eq!(Regex::new("a+").unwrap().replace_all(&million, "x").as_deref(), Ok("x"));
        assert_eq!(Regex::new("b").unwrap().split(&million).map(|parts| parts.len()), Ok(1));
        // A lookahead that scans the rest of the text at every position is
        // quadratic; it ends in the budget, not in a crash or a long wait.
        let slow = Regex::new("(?=a*b)a").unwrap().is_match(&million);
        assert!(slow.unwrap_err().0.contains("too expensive"));
    }

    #[test]
    fn one_budget_covers_a_whole_call() {
        // Each search is cheap, but there is one per character. The budget
        // is shared by all of them instead of starting afresh.
        let text = "ab".repeat(2_000);
        let re = Regex::new("(?=(ab)*$)a").unwrap();
        assert_eq!(re.is_match(&text), Ok(true));
        assert!(re.replace_all(&text, "x").is_err());
        assert!(re.split(&text).is_err());
        let mut steps = 200;
        assert!(Regex::new("a").unwrap().replace_all_within(&text, "x", &mut steps, usize::MAX).is_err());
        // Character classes are charged by their size.
        let class = format!("[{}]", "xyz".repeat(400));
        let (mut small, mut large) = (100_000, 100_000);
        Regex::new("[x]").unwrap().is_match_within("aaaaaaaaaa", &mut small).unwrap();
        Regex::new(&class).unwrap().is_match_within("aaaaaaaaaa", &mut large).unwrap();
        assert!(100_000 - large > 100 * (100_000 - small), "{small} {large}");
        // The caller can bound what a replacement or a split produces.
        let mut steps = 1_000_000;
        assert!(Regex::new("a").unwrap().replace_all_within("aaaa", "xxxx", &mut steps, 8).is_err());
        assert!(Regex::new("a").unwrap().split_within("bababab", &mut steps, 3).is_err());
        assert_eq!(Regex::new("a").unwrap().split_within("bababab", &mut steps, 4).unwrap().len(), 4);
    }

    #[test]
    fn patterns_have_a_size_limit() {
        assert!(Regex::new(&"a".repeat(MAX_PATTERN_CHARS)).is_ok());
        assert!(Regex::new(&"a".repeat(MAX_PATTERN_CHARS + 1)).unwrap_err().0.contains("longer than"));
        assert!(Regex::new("(a{1000}){1000}").unwrap_err().0.contains("too large"));
        assert!(Regex::new("((a{0,20}){0,20}){0,20}").is_ok());
        assert!(Regex::new("[a-z]{1000}").is_ok());
    }

    #[test]
    fn matches_are_those_of_a_backtracking_engine() {
        let found = |pattern: &str, text: &str| Regex::new(pattern).unwrap().replace_all(text, "<>").unwrap();
        assert_eq!(found("a|ab", "xabx"), "x<>bx", "the first alternative wins");
        assert_eq!(found("ab|a", "xabx"), "x<>x");
        assert_eq!(found("a+?", "aaa"), "<><><>", "lazy takes as little as it can");
        assert_eq!(found("a+", "aaa b aa"), "<> b <>");
        assert_eq!(found("<.+>", "<a><b>"), "<>");
        assert_eq!(found("<.+?>", "<a><b>"), "<><>");
        assert_eq!(found("(a|ab)(c|bcd)", "abcd"), "<>");
        assert_eq!(found("(a|ab)(c|b)", "abcd"), "<>cd");
        assert_eq!(found("x*", "axb"), "<>a<><>b<>");
        assert_eq!(found("é+", "caféé!"), "caf<>!");
        assert_eq!(found(r"\bé", "é é"), "é é", "word characters are ASCII");
        assert_eq!(found("(?!ab)a", "abac"), "ab<>c");
        assert_eq!(found("^a|b$", "abab"), "<>ba<>");
        assert_eq!(Regex::new("").unwrap().split("abc").unwrap(), vec!["abc"]);
        assert!(m("^(a?){3}a{3}$", "aaa"));
        assert!(m("^(?:a{2}){2,3}$", "aaaaaa"));
        assert!(!m("^(?:a{2}){2,3}$", "aaaaa"));
        assert!(m("^(|a)+$", "aa"));
        assert!(m("(?=(?=a)a(?!c))ab", "ab"));
    }

    #[test]
    fn replace_and_split() {
        let re = Regex::new(r"\s+").unwrap();
        assert_eq!(re.replace_all("a  b \t c", "_").unwrap(), "a_b_c");
        assert_eq!(re.split("a  b c").unwrap(), vec!["a", "b", "c"]);
        assert_eq!(Regex::new(",").unwrap().split("a,,b").unwrap(), vec!["a", "", "b"]);
    }
}
