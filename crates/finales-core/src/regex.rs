//! A small backtracking regular-expression engine.
//!
//! JSON Schema `pattern`, form field patterns and the FEEL `matches()`
//! function all need regular expressions, and the standard library has none.
//! This covers the ECMA-262 subset that JSON Schema recommends: literals,
//! `.`, character classes, `\d \w \s` (and negations), anchors, groups,
//! alternation, greedy and lazy quantifiers, and lookahead. Back-references
//! and flags are not supported.
//!
//! Matching is bounded by a step budget so that a hostile pattern cannot pin
//! a server thread.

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

#[derive(Clone, Debug)]
pub struct Regex {
    root: Node,
}

const STEP_LIMIT: usize = 500_000;
const MAX_REPEAT: u32 = 1000;

impl Regex {
    pub fn new(pattern: &str) -> Result<Regex, RegexError> {
        let chars: Vec<char> = pattern.chars().collect();
        let mut p = Parser { chars: &chars, pos: 0, depth: 0 };
        let root = p.alternation()?;
        if p.pos != chars.len() {
            return Err(RegexError(format!("unexpected ')' at position {}", p.pos)));
        }
        Ok(Regex { root })
    }

    /// True if the pattern matches anywhere in `text`.
    pub fn is_match(&self, text: &str) -> Result<bool, RegexError> {
        let chars: Vec<char> = text.chars().collect();
        Ok(self.find_in(&chars, 0)?.is_some())
    }

    /// Finds the leftmost match at or after `from`, as a char-index range.
    fn find_in(&self, text: &[char], from: usize) -> Result<Option<(usize, usize)>, RegexError> {
        let mut m = Matcher { text, steps: 0 };
        for start in from..=text.len() {
            let mut end = None;
            let hit = m.run(&self.root, start, &mut |_: &mut Matcher<'_>, p: usize| {
                end = Some(p);
                true
            });
            if m.steps > STEP_LIMIT {
                return Err(RegexError("pattern is too expensive to evaluate on this input".into()));
            }
            if hit {
                return Ok(end.map(|e| (start, e)));
            }
        }
        Ok(None)
    }

    /// Replaces every non-overlapping match with `replacement` (inserted
    /// literally; group references are not expanded).
    pub fn replace_all(&self, text: &str, replacement: &str) -> Result<String, RegexError> {
        let chars: Vec<char> = text.chars().collect();
        let mut out = String::new();
        let mut pos = 0;
        while pos <= chars.len() {
            match self.find_in(&chars, pos)? {
                Some((s, e)) => {
                    out.extend(&chars[pos..s]);
                    out.push_str(replacement);
                    if e == s {
                        // Empty match: copy one char to make progress.
                        if s < chars.len() {
                            out.push(chars[s]);
                        }
                        pos = s + 1;
                    } else {
                        pos = e;
                    }
                }
                None => {
                    out.extend(&chars[pos..]);
                    break;
                }
            }
        }
        Ok(out)
    }

    /// Splits `text` around matches of the pattern.
    pub fn split(&self, text: &str) -> Result<Vec<String>, RegexError> {
        let chars: Vec<char> = text.chars().collect();
        let mut parts = Vec::new();
        let mut piece_start = 0;
        let mut pos = 0;
        while pos <= chars.len() {
            match self.find_in(&chars, pos)? {
                Some((s, e)) if e > s => {
                    parts.push(chars[piece_start..s].iter().collect());
                    piece_start = e;
                    pos = e;
                }
                Some((s, _)) => pos = s + 1,
                None => break,
            }
        }
        parts.push(chars[piece_start..].iter().collect());
        Ok(parts)
    }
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

struct Matcher<'a> {
    text: &'a [char],
    steps: usize,
}

type Cont<'k, 'a> = &'k mut dyn FnMut(&mut Matcher<'a>, usize) -> bool;

impl<'a> Matcher<'a> {
    fn run(&mut self, node: &Node, pos: usize, k: Cont<'_, 'a>) -> bool {
        self.steps += 1;
        if self.steps > STEP_LIMIT {
            return false;
        }
        match node {
            Node::Char(c) => self.text.get(pos) == Some(c) && k(self, pos + 1),
            Node::Any => matches!(self.text.get(pos), Some(c) if *c != '\n') && k(self, pos + 1),
            Node::Class { negated, items } => match self.text.get(pos) {
                Some(c) => class_matches(items, *c) != *negated && k(self, pos + 1),
                None => false,
            },
            Node::Start => pos == 0 && k(self, pos),
            Node::End => pos == self.text.len() && k(self, pos),
            Node::WordBoundary(want) => {
                let before = pos > 0 && is_word(self.text[pos - 1]);
                let after = self.text.get(pos).is_some_and(|c| is_word(*c));
                ((before != after) == *want) && k(self, pos)
            }
            Node::Concat(items) => self.concat(items, pos, k),
            Node::Alt(branches) => branches.iter().any(|b| self.run(b, pos, &mut *k)),
            Node::Repeat { node, min, max, greedy } => self.repeat(node, *min, *max, *greedy, 0, pos, k),
            Node::Look { node, negative } => {
                let found = self.run(node, pos, &mut |_: &mut Matcher<'a>, _: usize| true);
                found != *negative && k(self, pos)
            }
        }
    }

    fn concat(&mut self, items: &[Node], pos: usize, k: Cont<'_, 'a>) -> bool {
        match items.split_first() {
            None => k(self, pos),
            Some((first, rest)) => {
                self.run(first, pos, &mut |me: &mut Matcher<'a>, p: usize| me.concat(rest, p, &mut *k))
            }
        }
    }

    // The two branches differ in evaluation order, which is the whole point:
    // greedy tries another iteration first, lazy tries the continuation first.
    #[allow(clippy::too_many_arguments, clippy::if_same_then_else)]
    fn repeat(
        &mut self,
        node: &Node,
        min: u32,
        max: Option<u32>,
        greedy: bool,
        count: u32,
        pos: usize,
        k: Cont<'_, 'a>,
    ) -> bool {
        let may_continue = max.is_none_or(|m| count < m);
        let again = |me: &mut Matcher<'a>, k: Cont<'_, 'a>| {
            me.run(node, pos, &mut |me2: &mut Matcher<'a>, p: usize| {
                // An iteration that consumed nothing cannot make progress.
                if p == pos && count >= min {
                    return false;
                }
                me2.repeat(node, min, max, greedy, count + 1, p, &mut *k)
            })
        };
        if greedy {
            (may_continue && again(self, &mut *k)) || (count >= min && k(self, pos))
        } else {
            (count >= min && k(self, pos)) || (may_continue && again(self, &mut *k))
        }
    }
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
    fn catastrophic_patterns_hit_the_budget_instead_of_hanging() {
        let re = Regex::new("^(a+)+$").unwrap();
        let text = "a".repeat(40) + "b";
        assert!(re.is_match(&text).is_err());
    }

    #[test]
    fn replace_and_split() {
        let re = Regex::new(r"\s+").unwrap();
        assert_eq!(re.replace_all("a  b \t c", "_").unwrap(), "a_b_c");
        assert_eq!(re.split("a  b c").unwrap(), vec!["a", "b", "c"]);
        assert_eq!(Regex::new(",").unwrap().split("a,,b").unwrap(), vec!["a", "", "b"]);
    }
}
