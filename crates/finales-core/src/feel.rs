//! A practical subset of FEEL, the expression language of DMN and Camunda 8.
//!
//! Gateway conditions, input/output mappings, script tasks and form
//! conditions are written in it. Supported: literals, variables and paths
//! (`result.conductivity.values[1]`), arithmetic, comparison, `and`/`or`
//! with FEEL's three-valued logic, `if/then/else`, `for … in … return`,
//! `some/every … satisfies`, `between`, `in` with ranges and lists, list and
//! context literals, list filters (`cells[item.ok]`), 1-based indexing, and
//! the built-in functions listed in [`BUILTINS`].
//!
//! Not supported: temporal types (dates are plain ISO strings here),
//! user-defined functions, and named arguments. As in FEEL, type errors and
//! missing variables evaluate to `null` rather than failing; only syntax
//! errors and unknown functions are reported as errors.
//!
//! For leniency with Camunda 7 models, `==`, `&&`, `||` and `!` are accepted
//! as aliases of `=`, `and`, `or` and `not`.
//!
//! Expressions come from users, so everything about them is bounded:
//!
//! - Parentheses, lists and contexts nest at most 120 deep, and the parsed
//!   expression is at most [`MAX_HEIGHT`] operations tall. A chain such as
//!   `a + b + c + …` or `a.b.c.…` counts one per link, so chains longer
//!   than that are refused. Parsing, evaluating and dropping an expression
//!   therefore need a small, fixed amount of stack.
//! - An evaluation has a work budget of 200,000 units. Every operation
//!   costs one; a value that is built, copied or read from a variable also
//!   costs one per element and one per 32 bytes of text.
//! - No single string may exceed 1 MiB and no list or context 100,000
//!   elements.
//! - All regular expressions of one evaluation share one step budget.

use crate::json::{Json, Map};
use crate::regex::Regex;
use std::cmp::Ordering;
use std::fmt;

#[derive(Clone, Debug, PartialEq)]
pub struct FeelError {
    pub message: String,
    /// Character offset in the source, when known.
    pub position: Option<usize>,
}

impl FeelError {
    fn new(message: impl Into<String>) -> Self {
        FeelError { message: message.into(), position: None }
    }

    fn at(message: impl Into<String>, position: usize) -> Self {
        FeelError { message: message.into(), position: Some(position) }
    }
}

impl fmt::Display for FeelError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.position {
            Some(p) => write!(f, "{} (at character {})", self.message, p + 1),
            None => f.write_str(&self.message),
        }
    }
}

impl std::error::Error for FeelError {}

/// Variables visible to an expression. Later layers shadow earlier ones.
#[derive(Clone, Default)]
pub struct Scope<'a> {
    layers: Vec<&'a Map>,
}

impl<'a> Scope<'a> {
    pub fn new() -> Self {
        Scope { layers: Vec::new() }
    }

    pub fn of(layers: &[&'a Map]) -> Self {
        Scope { layers: layers.to_vec() }
    }

    pub fn layer(mut self, map: &'a Map) -> Self {
        self.layers.push(map);
        self
    }

    fn lookup(&self, name: &str) -> Option<&'a Json> {
        self.layers.iter().rev().find_map(|m| m.get(name))
    }
}

/// A parsed expression.
#[derive(Clone, Debug)]
pub struct Expr {
    root: Node,
}

/// Parses an expression (without a leading `=`).
pub fn parse(source: &str) -> Result<Expr, FeelError> {
    let toks = lex(source)?;
    let steps = 100_000 + 8 * toks.len();
    let mut p = Parser { toks, pos: 0, depth: 0, calls: 0, high: 0, steps, end: source.chars().count() };
    let root = p.expr()?;
    if p.pos < p.toks.len() {
        return Err(FeelError::at("unexpected input after the end of the expression", p.toks[p.pos].1));
    }
    Ok(Expr { root })
}

impl Expr {
    pub fn eval(&self, scope: &Scope) -> Result<Json, FeelError> {
        let mut ev = Eval { scope, bound: Vec::new(), budget: WORK_BUDGET, regex_steps: REGEX_STEPS, depth: 0 };
        ev.eval(&self.root)
    }
}

/// Parses and evaluates `source` in one step.
pub fn evaluate(source: &str, scope: &Scope) -> Result<Json, FeelError> {
    parse(source)?.eval(scope)
}

/// Returns the expression inside `= expr` or `${expr}`, or `None` when the
/// attribute value is a static string.
pub fn expression_of(attribute: &str) -> Option<&str> {
    let trimmed = attribute.trim();
    if let Some(rest) = trimmed.strip_prefix('=') {
        return Some(rest);
    }
    trimmed.strip_prefix("${").and_then(|r| r.strip_suffix('}'))
}

/// Evaluates a model attribute the way Zeebe does: values starting with `=`
/// are expressions, everything else is a static string.
pub fn evaluate_attribute(attribute: &str, scope: &Scope) -> Result<Json, FeelError> {
    match expression_of(attribute) {
        Some(source) => evaluate(source, scope),
        None => Ok(Json::Str(attribute.to_string())),
    }
}

/// Evaluates a condition, accepting it with or without the `=` prefix.
pub fn evaluate_condition(condition: &str, scope: &Scope) -> Result<Json, FeelError> {
    evaluate(expression_of(condition).unwrap_or(condition), scope)
}

/// Checks the syntax of an attribute value; static strings always pass.
pub fn check_attribute(attribute: &str) -> Result<(), FeelError> {
    match expression_of(attribute) {
        Some(source) => parse(source).map(|_| ()),
        None => Ok(()),
    }
}

// ------------------------------------------------------------------ lexer

#[derive(Clone, Debug, PartialEq)]
enum Tok {
    Num(Json),
    Str(String),
    Name(String),
    Sym(&'static str),
}

const SYMBOLS: [&str; 22] = [
    "**", "..", "!=", "<=", ">=", "==", "&&", "||", "+", "-", "*", "/", "=", "<", ">", "(", ")", "[", "]", "{", "}",
    ",",
];

fn lex(source: &str) -> Result<Vec<(Tok, usize)>, FeelError> {
    let chars: Vec<char> = source.chars().collect();
    let mut toks = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        let start = i;
        if c.is_whitespace() {
            i += 1;
        } else if c == '/' && chars.get(i + 1) == Some(&'/') {
            while i < chars.len() && chars[i] != '\n' {
                i += 1;
            }
        } else if c.is_ascii_digit() || (c == '.' && chars.get(i + 1).is_some_and(char::is_ascii_digit)) {
            while i < chars.len() && chars[i].is_ascii_digit() {
                i += 1;
            }
            let mut float = false;
            if chars.get(i) == Some(&'.') && chars.get(i + 1).is_some_and(char::is_ascii_digit) {
                float = true;
                i += 1;
                while i < chars.len() && chars[i].is_ascii_digit() {
                    i += 1;
                }
            }
            if matches!(chars.get(i), Some('e' | 'E')) {
                let mut j = i + 1;
                if matches!(chars.get(j), Some('+' | '-')) {
                    j += 1;
                }
                if chars.get(j).is_some_and(char::is_ascii_digit) {
                    float = true;
                    while j < chars.len() && chars[j].is_ascii_digit() {
                        j += 1;
                    }
                    i = j;
                }
            }
            let text: String = chars[start..i].iter().collect();
            let value = if float {
                text.parse::<f64>().ok().map(Json::Float)
            } else {
                text.parse::<i64>().ok().map(Json::Int).or_else(|| text.parse::<f64>().ok().map(Json::Float))
            };
            toks.push((Tok::Num(value.ok_or_else(|| FeelError::at("invalid number", start))?), start));
        } else if c == '"' {
            i += 1;
            let mut text = String::new();
            loop {
                match chars.get(i) {
                    None => return Err(FeelError::at("unterminated string", start)),
                    Some('"') => {
                        i += 1;
                        break;
                    }
                    Some('\\') => {
                        i += 1;
                        match chars.get(i) {
                            Some('n') => text.push('\n'),
                            Some('t') => text.push('\t'),
                            Some('r') => text.push('\r'),
                            Some('u') => {
                                let hex: String = chars.get(i + 1..i + 5).unwrap_or(&[]).iter().collect();
                                let code = u32::from_str_radix(&hex, 16)
                                    .ok()
                                    .filter(|_| hex.len() == 4)
                                    .and_then(char::from_u32)
                                    .ok_or_else(|| FeelError::at("invalid \\u escape", i))?;
                                text.push(code);
                                i += 4;
                            }
                            Some(quoted @ ('"' | '\\' | '\'' | '/')) => text.push(*quoted),
                            // Unknown escapes keep their backslash so that a
                            // pattern like "\d+" works without doubling it.
                            Some(other) => {
                                text.push('\\');
                                text.push(*other);
                            }
                            None => return Err(FeelError::at("unterminated string", start)),
                        }
                        i += 1;
                    }
                    Some(other) => {
                        text.push(*other);
                        i += 1;
                    }
                }
            }
            toks.push((Tok::Str(text), start));
        } else if c == '`' {
            let close = chars[i + 1..]
                .iter()
                .position(|x| *x == '`')
                .ok_or_else(|| FeelError::at("unterminated quoted name", start))?;
            toks.push((Tok::Name(chars[i + 1..i + 1 + close].iter().collect()), start));
            i += close + 2;
        } else if c.is_alphabetic() || c == '_' {
            while i < chars.len() && (chars[i].is_alphanumeric() || chars[i] == '_') {
                i += 1;
            }
            toks.push((Tok::Name(chars[start..i].iter().collect()), start));
        } else if c == '.' {
            if chars.get(i + 1) == Some(&'.') {
                toks.push((Tok::Sym(".."), start));
                i += 2;
            } else {
                toks.push((Tok::Sym("."), start));
                i += 1;
            }
        } else if c == ':' {
            toks.push((Tok::Sym(":"), start));
            i += 1;
        } else if c == '!' && chars.get(i + 1) != Some(&'=') {
            toks.push((Tok::Sym("!"), start));
            i += 1;
        } else {
            let rest: String = chars[i..chars.len().min(i + 2)].iter().collect();
            let sym = SYMBOLS
                .iter()
                .find(|s| rest.starts_with(**s))
                .ok_or_else(|| FeelError::at(format!("unexpected character '{c}'"), start))?;
            i += sym.len();
            toks.push((
                match *sym {
                    "==" => Tok::Sym("="),
                    "&&" => Tok::Name("and".into()),
                    "||" => Tok::Name("or".into()),
                    other => Tok::Sym(other),
                },
                start,
            ));
        }
    }
    Ok(toks)
}

// ----------------------------------------------------------------- parser

#[derive(Clone, Copy, Debug, PartialEq)]
enum Op {
    Add,
    Sub,
    Mul,
    Div,
    Pow,
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
    And,
    Or,
}

#[derive(Clone, Debug)]
enum Test {
    Range { lo: Node, hi: Node, lo_open: bool, hi_open: bool },
    Cmp(Op, Node),
    Value(Node),
}

#[derive(Clone, Debug)]
enum Node {
    Lit(Json),
    Name(String),
    Path(Box<Node>, String),
    Index(Box<Node>, Box<Node>),
    Call(String, Vec<Node>, usize),
    Neg(Box<Node>),
    Bin(Op, Box<Node>, Box<Node>),
    If(Box<Node>, Box<Node>, Box<Node>),
    For(Vec<(String, Node)>, Box<Node>),
    Quant { every: bool, var: String, list: Box<Node>, cond: Box<Node> },
    Range(Box<Node>, Box<Node>),
    List(Vec<Node>),
    Context(Vec<(String, Node)>),
    Between(Box<Node>, Box<Node>, Box<Node>),
    In(Box<Node>, Vec<Test>),
}

const KEYWORDS: [&str; 15] = [
    "true",
    "false",
    "null",
    "and",
    "or",
    "if",
    "then",
    "else",
    "for",
    "in",
    "return",
    "some",
    "every",
    "satisfies",
    "between",
];

/// Every built-in function name. Multi-word names are matched greedily.
pub const BUILTINS: [&str; 67] = [
    "string",
    "number",
    "not",
    "is defined",
    "get or else",
    "abs",
    "floor",
    "ceiling",
    "round",
    "decimal",
    "round up",
    "round down",
    "round half up",
    "round half down",
    "min",
    "max",
    "sum",
    "mean",
    "median",
    "stddev",
    "product",
    "count",
    "sqrt",
    "log",
    "exp",
    "modulo",
    "odd",
    "even",
    "string length",
    "substring",
    "upper case",
    "lower case",
    "contains",
    "starts with",
    "ends with",
    "matches",
    "replace",
    "split",
    "string join",
    "trim",
    "substring before",
    "substring after",
    "list contains",
    "append",
    "concatenate",
    "insert before",
    "remove",
    "reverse",
    "index of",
    "union",
    "distinct values",
    "flatten",
    "sort",
    "sublist",
    "all",
    "any",
    "get value",
    "get entries",
    "context put",
    "context merge",
    "now",
    "today",
    "uuid",
    "random number",
    "is empty",
    "last",
    "keys",
];

/// How deep parentheses, lists, contexts, calls and the like may nest. The
/// parser recurses once per level.
const MAX_NESTING: usize = 120;

/// The tallest expression tree that is accepted. The evaluator recurses
/// once per level, and so does dropping the tree.
pub const MAX_HEIGHT: usize = 200;

struct Parser {
    toks: Vec<(Tok, usize)>,
    pos: usize,
    depth: usize,
    /// How many expressions are being parsed inside one another. `depth`
    /// counts only while a primary is open; an index (`a[b[c[…`) or a
    /// test (`1 in (1 in (…`) starts a new expression after its primary
    /// is closed, and nests all the same.
    calls: usize,
    /// The height of the tallest node parsed since the enclosing node was
    /// begun; see [`Parser::begin`].
    high: usize,
    /// Operands that may still be parsed. Telling a range or a list of
    /// tests from a plain value after `in` means parsing it up to three
    /// times, and that multiplies when such tests are nested. An honest
    /// expression needs about one step per token.
    steps: usize,
    end: usize,
}

impl Parser {
    fn here(&self) -> usize {
        self.toks.get(self.pos).map_or(self.end, |t| t.1)
    }

    fn peek(&self) -> Option<&Tok> {
        self.toks.get(self.pos).map(|t| &t.0)
    }

    fn is_sym(&self, sym: &str) -> bool {
        matches!(self.peek(), Some(Tok::Sym(s)) if *s == sym)
    }

    fn is_word(&self, word: &str) -> bool {
        matches!(self.peek(), Some(Tok::Name(n)) if n == word)
    }

    fn eat_sym(&mut self, sym: &str) -> bool {
        let hit = self.is_sym(sym);
        if hit {
            self.pos += 1;
        }
        hit
    }

    fn eat_word(&mut self, word: &str) -> bool {
        let hit = self.is_word(word);
        if hit {
            self.pos += 1;
        }
        hit
    }

    fn expect_sym(&mut self, sym: &str) -> Result<(), FeelError> {
        if self.eat_sym(sym) {
            Ok(())
        } else {
            Err(FeelError::at(format!("expected '{sym}'"), self.here()))
        }
    }

    fn expect_word(&mut self, word: &str) -> Result<(), FeelError> {
        if self.eat_word(word) {
            Ok(())
        } else {
            Err(FeelError::at(format!("expected '{word}'"), self.here()))
        }
    }

    fn name(&mut self) -> Result<String, FeelError> {
        match self.peek() {
            Some(Tok::Name(n)) if !KEYWORDS.contains(&n.as_str()) => {
                let n = n.clone();
                self.pos += 1;
                Ok(n)
            }
            _ => Err(FeelError::at("expected a name", self.here())),
        }
    }

    fn too_deep(&self) -> FeelError {
        FeelError::at("expression is nested too deeply or chains too many operations", self.here())
    }

    // Height accounting. Every function that puts a node on top of nodes it
    // has parsed brackets its work with `begin` and `end` and calls `bump`
    // for each node it adds. Between the two, `high` is the height of what
    // has been built so far; afterwards it is the tallest of that and of
    // what the caller had built before. A chain built in a loop grows by
    // one per link, which is what keeps left-deep trees shallow.

    fn begin(&mut self) -> usize {
        std::mem::take(&mut self.high)
    }

    fn bump(&mut self) -> Result<(), FeelError> {
        self.high += 1;
        if self.high > MAX_HEIGHT {
            return Err(self.too_deep());
        }
        Ok(())
    }

    fn end(&mut self, saved: usize) {
        self.high = self.high.max(saved);
    }

    fn expr(&mut self) -> Result<Node, FeelError> {
        self.calls += 1;
        let node = if self.calls > MAX_NESTING + 8 { Err(self.too_deep()) } else { self.or() };
        // Counted down on failure too: the parser tries some readings and
        // falls back to others.
        self.calls -= 1;
        node
    }

    fn or(&mut self) -> Result<Node, FeelError> {
        let saved = self.begin();
        let mut left = self.and()?;
        while self.eat_word("or") {
            let right = self.and()?;
            self.bump()?;
            left = Node::Bin(Op::Or, Box::new(left), Box::new(right));
        }
        self.end(saved);
        Ok(left)
    }

    fn and(&mut self) -> Result<Node, FeelError> {
        let saved = self.begin();
        let mut left = self.comparison()?;
        while self.eat_word("and") {
            let right = self.comparison()?;
            self.bump()?;
            left = Node::Bin(Op::And, Box::new(left), Box::new(right));
        }
        self.end(saved);
        Ok(left)
    }

    fn comparison_op(&self) -> Option<Op> {
        match self.peek() {
            Some(Tok::Sym("=")) => Some(Op::Eq),
            Some(Tok::Sym("!=")) => Some(Op::Ne),
            Some(Tok::Sym("<")) => Some(Op::Lt),
            Some(Tok::Sym("<=")) => Some(Op::Le),
            Some(Tok::Sym(">")) => Some(Op::Gt),
            Some(Tok::Sym(">=")) => Some(Op::Ge),
            _ => None,
        }
    }

    fn comparison(&mut self) -> Result<Node, FeelError> {
        let saved = self.begin();
        let left = self.additive()?;
        let node = if let Some(op) = self.comparison_op() {
            self.pos += 1;
            let right = self.additive()?;
            self.bump()?;
            Node::Bin(op, Box::new(left), Box::new(right))
        } else if self.eat_word("between") {
            let lo = self.additive()?;
            self.expect_word("and")?;
            let hi = self.additive()?;
            self.bump()?;
            Node::Between(Box::new(left), Box::new(lo), Box::new(hi))
        } else if self.eat_word("in") {
            let tests = self.tests()?;
            self.bump()?;
            Node::In(Box::new(left), tests)
        } else {
            left
        };
        self.end(saved);
        Ok(node)
    }

    /// The right-hand side of `in`: a range, a list, or `(test, test, …)`.
    fn tests(&mut self) -> Result<Vec<Test>, FeelError> {
        if let Some(range) = self.try_range()? {
            return Ok(vec![range]);
        }
        if self.is_sym("(") {
            let save = (self.pos, self.depth, self.high);
            self.pos += 1;
            let mut tests = vec![self.test()?];
            while self.eat_sym(",") {
                tests.push(self.test()?);
            }
            if self.eat_sym(")") && tests.len() > 1 {
                return Ok(tests);
            }
            (self.pos, self.depth, self.high) = save; // a parenthesised expression after all
        }
        Ok(vec![self.test()?])
    }

    fn test(&mut self) -> Result<Test, FeelError> {
        if let Some(range) = self.try_range()? {
            return Ok(range);
        }
        if let Some(op) = self.comparison_op() {
            self.pos += 1;
            return Ok(Test::Cmp(op, self.additive()?));
        }
        Ok(Test::Value(self.additive()?))
    }

    /// Parses `[a..b]`, `(a..b]`, `[a..b)` or `(a..b)` if one starts here.
    fn try_range(&mut self) -> Result<Option<Test>, FeelError> {
        let lo_open = match self.peek() {
            Some(Tok::Sym("[")) => false,
            Some(Tok::Sym("(")) => true,
            _ => return Ok(None),
        };
        let save = self.pos;
        let (depth, high) = (self.depth, self.high);
        self.pos += 1;
        let attempt = (|| -> Result<Option<Test>, FeelError> {
            let lo = self.additive()?;
            if !self.eat_sym("..") {
                return Ok(None);
            }
            let hi = self.additive()?;
            let hi_open = if self.eat_sym("]") {
                false
            } else if self.eat_sym(")") {
                true
            } else {
                return Err(FeelError::at("expected ']' or ')' to close the range", self.here()));
            };
            Ok(Some(Test::Range { lo, hi, lo_open, hi_open }))
        })();
        match attempt {
            Ok(Some(range)) => Ok(Some(range)),
            Ok(None) | Err(_) if !self.range_committed(save) => {
                (self.pos, self.depth, self.high) = (save, depth, high);
                Ok(None)
            }
            other => other,
        }
    }

    /// True once a `..` has been consumed after `save`, at which point a
    /// failure is a real syntax error rather than "not a range".
    fn range_committed(&self, save: usize) -> bool {
        self.toks[save..self.pos.min(self.toks.len())].iter().any(|t| t.0 == Tok::Sym(".."))
    }

    fn additive(&mut self) -> Result<Node, FeelError> {
        let saved = self.begin();
        let mut left = self.multiplicative()?;
        loop {
            let op = if self.eat_sym("+") {
                Op::Add
            } else if self.eat_sym("-") {
                Op::Sub
            } else {
                self.end(saved);
                return Ok(left);
            };
            let right = self.multiplicative()?;
            self.bump()?;
            left = Node::Bin(op, Box::new(left), Box::new(right));
        }
    }

    fn multiplicative(&mut self) -> Result<Node, FeelError> {
        let saved = self.begin();
        let mut left = self.power()?;
        loop {
            let op = if self.eat_sym("*") {
                Op::Mul
            } else if self.eat_sym("/") {
                Op::Div
            } else {
                self.end(saved);
                return Ok(left);
            };
            let right = self.power()?;
            self.bump()?;
            left = Node::Bin(op, Box::new(left), Box::new(right));
        }
    }

    fn power(&mut self) -> Result<Node, FeelError> {
        let saved = self.begin();
        let mut left = self.unary()?;
        while self.eat_sym("**") {
            let right = self.unary()?;
            self.bump()?;
            left = Node::Bin(Op::Pow, Box::new(left), Box::new(right));
        }
        self.end(saved);
        Ok(left)
    }

    /// Prefix operators are collected in a loop, not by recursion: there
    /// may be a hundred thousand of them.
    fn unary(&mut self) -> Result<Node, FeelError> {
        let saved = self.begin();
        // `None` is a minus sign; `Some` is a `!` and where it stands.
        let mut prefixes: Vec<Option<usize>> = Vec::new();
        loop {
            if self.is_sym("-") {
                prefixes.push(None);
            } else if self.is_sym("!") {
                prefixes.push(Some(self.here()));
            } else {
                break;
            }
            if prefixes.len() > MAX_HEIGHT {
                return Err(self.too_deep());
            }
            self.pos += 1;
        }
        let mut node = self.postfix()?;
        for prefix in prefixes.into_iter().rev() {
            self.bump()?;
            node = match prefix {
                None => Node::Neg(Box::new(node)),
                Some(at) => Node::Call("not".into(), vec![node], at),
            };
        }
        self.end(saved);
        Ok(node)
    }

    fn postfix(&mut self) -> Result<Node, FeelError> {
        let saved = self.begin();
        let mut node = self.primary()?;
        loop {
            if self.eat_sym(".") {
                let member = self.member_name()?;
                self.bump()?;
                node = Node::Path(Box::new(node), member);
            } else if self.eat_sym("[") {
                let index = self.expr()?;
                self.expect_sym("]")?;
                self.bump()?;
                node = Node::Index(Box::new(node), Box::new(index));
            } else {
                self.end(saved);
                return Ok(node);
            }
        }
    }

    /// A name after `.`; keywords are fine there (`x.in`, `range.return`).
    fn member_name(&mut self) -> Result<String, FeelError> {
        match self.peek() {
            Some(Tok::Name(n)) => {
                let n = n.clone();
                self.pos += 1;
                Ok(n)
            }
            _ => Err(FeelError::at("expected a property name after '.'", self.here())),
        }
    }

    /// If a built-in function call starts here, returns its name and the
    /// number of tokens the name spans.
    fn builtin_here(&self) -> Option<(String, usize)> {
        for words in (1..=3).rev() {
            let mut parts = Vec::with_capacity(words);
            for offset in 0..words {
                match self.toks.get(self.pos + offset) {
                    Some((Tok::Name(n), _)) => parts.push(n.as_str()),
                    _ => break,
                }
            }
            if parts.len() != words {
                continue;
            }
            let name = parts.join(" ");
            let call_follows = matches!(self.toks.get(self.pos + words), Some((Tok::Sym("("), _)));
            if call_follows && BUILTINS.contains(&name.as_str()) {
                return Some((name, words));
            }
        }
        None
    }

    fn primary(&mut self) -> Result<Node, FeelError> {
        self.steps = self
            .steps
            .checked_sub(1)
            .ok_or_else(|| FeelError::at("expression is too intricate to parse", self.here()))?;
        // Every way in which the parser calls itself leads through here,
        // whichever construct does the nesting.
        self.depth += 1;
        if self.depth > MAX_NESTING {
            return Err(self.too_deep());
        }
        let node = if self.eat_sym("(") {
            // Parentheses add no node of their own.
            let inner = self.expr()?;
            self.expect_sym(")")?;
            inner
        } else {
            let saved = self.begin();
            let node = self.construct()?;
            self.bump()?;
            self.end(saved);
            node
        };
        self.depth -= 1;
        Ok(node)
    }

    /// A literal, a name, or one of the constructs that start with a
    /// keyword or a bracket: one node on top of whatever it contains.
    fn construct(&mut self) -> Result<Node, FeelError> {
        let at = self.here();
        let tok = self.peek().cloned().ok_or_else(|| FeelError::at("unexpected end of expression", at))?;
        match tok {
            Tok::Num(n) => {
                self.pos += 1;
                Ok(Node::Lit(n))
            }
            Tok::Str(s) => {
                self.pos += 1;
                Ok(Node::Lit(Json::Str(s)))
            }
            Tok::Sym("[") => {
                self.pos += 1;
                let mut items = Vec::new();
                if !self.eat_sym("]") {
                    loop {
                        items.push(self.expr()?);
                        if self.eat_sym("]") {
                            break;
                        }
                        self.expect_sym(",")?;
                    }
                }
                Ok(Node::List(items))
            }
            Tok::Sym("{") => {
                self.pos += 1;
                let mut entries = Vec::new();
                if !self.eat_sym("}") {
                    loop {
                        let key = match self.peek().cloned() {
                            Some(Tok::Str(s)) | Some(Tok::Name(s)) => {
                                self.pos += 1;
                                s
                            }
                            _ => return Err(FeelError::at("expected a context key", self.here())),
                        };
                        self.expect_sym(":")?;
                        entries.push((key, self.expr()?));
                        if self.eat_sym("}") {
                            break;
                        }
                        self.expect_sym(",")?;
                    }
                }
                Ok(Node::Context(entries))
            }
            Tok::Name(word) => {
                if let Some((name, words)) = self.builtin_here() {
                    self.pos += words + 1; // name and '('
                    let mut args = Vec::new();
                    if !self.eat_sym(")") {
                        loop {
                            args.push(self.expr()?);
                            if self.eat_sym(")") {
                                break;
                            }
                            self.expect_sym(",")?;
                        }
                    }
                    return Ok(Node::Call(name, args, at));
                }
                self.pos += 1;
                match word.as_str() {
                    "true" => Ok(Node::Lit(Json::Bool(true))),
                    "false" => Ok(Node::Lit(Json::Bool(false))),
                    "null" => Ok(Node::Lit(Json::Null)),
                    "if" => {
                        let cond = self.expr()?;
                        self.expect_word("then")?;
                        let then = self.expr()?;
                        self.expect_word("else")?;
                        let otherwise = self.expr()?;
                        Ok(Node::If(Box::new(cond), Box::new(then), Box::new(otherwise)))
                    }
                    "for" => {
                        let mut iterations = Vec::new();
                        loop {
                            let var = self.name()?;
                            self.expect_word("in")?;
                            let mut source = self.additive()?;
                            if self.eat_sym("..") {
                                let to = self.additive()?;
                                self.bump()?;
                                source = Node::Range(Box::new(source), Box::new(to));
                            }
                            iterations.push((var, source));
                            if !self.eat_sym(",") {
                                break;
                            }
                            // The evaluator nests once per variable.
                            self.bump()?;
                        }
                        self.expect_word("return")?;
                        Ok(Node::For(iterations, Box::new(self.expr()?)))
                    }
                    "some" | "every" => {
                        let var = self.name()?;
                        self.expect_word("in")?;
                        let list = self.additive()?;
                        self.expect_word("satisfies")?;
                        Ok(Node::Quant {
                            every: word == "every",
                            var,
                            list: Box::new(list),
                            cond: Box::new(self.expr()?),
                        })
                    }
                    w if KEYWORDS.contains(&w) => Err(FeelError::at(format!("unexpected keyword '{w}'"), at)),
                    _ => {
                        if self.is_sym("(") {
                            return Err(FeelError::at(format!("unknown function '{word}'"), at));
                        }
                        Ok(Node::Name(word))
                    }
                }
            }
            Tok::Sym(other) => Err(FeelError::at(format!("unexpected '{other}'"), at)),
        }
    }
}

// -------------------------------------------------------------- evaluator

/// Work units of one evaluation.
const WORK_BUDGET: usize = 200_000;
/// The longest string an expression may hold, in bytes.
pub const MAX_STRING_BYTES: usize = 1 << 20;
/// The longest list or largest context an expression may hold.
pub const MAX_ITEMS: usize = 100_000;
/// Steps that the regular expressions of one evaluation may take together.
const REGEX_STEPS: usize = 20_000_000;
/// How deep the evaluator may recurse. The parser keeps expressions below
/// [`MAX_HEIGHT`]; this is the second line of defence.
const MAX_EVAL_DEPTH: usize = MAX_HEIGHT + 56;

static NULL: Json = Json::Null;

fn too_large() -> FeelError {
    FeelError::new("expression builds a value that is too large")
}

fn too_much_work() -> FeelError {
    FeelError::new("expression does too much work; reduce the size of the loops or lists involved")
}

/// Adds the cost of holding `v` to `total`: one unit per value and one per
/// 32 bytes of text. Fails as soon as the value breaks a size limit or the
/// total passes `limit`, without looking at the rest.
fn weigh_into(v: &Json, total: &mut usize, limit: usize) -> Result<(), FeelError> {
    *total += 1;
    match v {
        Json::Str(s) => {
            if s.len() > MAX_STRING_BYTES {
                return Err(too_large());
            }
            *total += s.len() / 32;
        }
        Json::Arr(items) => {
            if items.len() > MAX_ITEMS {
                return Err(too_large());
            }
            for item in items {
                weigh_into(item, total, limit)?;
            }
        }
        Json::Obj(map) => {
            if map.len() > MAX_ITEMS {
                return Err(too_large());
            }
            for (key, value) in map.iter() {
                *total += key.len() / 32;
                weigh_into(value, total, limit)?;
            }
        }
        _ => {}
    }
    if *total > limit {
        return Err(too_much_work());
    }
    Ok(())
}

struct Eval<'s, 'a> {
    scope: &'s Scope<'a>,
    bound: Vec<(String, Json)>,
    budget: usize,
    regex_steps: usize,
    depth: usize,
}

fn tidy(x: f64) -> f64 {
    // FEEL numbers are decimal. Rounding binary results to 15 significant
    // digits makes `0.1 + 0.2 = 0.3` hold, as authors expect.
    if x == 0.0 || !x.is_finite() {
        return x;
    }
    format!("{x:.14e}").parse().unwrap_or(x)
}

fn number(x: f64) -> Json {
    if !x.is_finite() {
        return Json::Null;
    }
    let x = tidy(x);
    if x.fract() == 0.0 && x.abs() < 9.0e15 {
        Json::Int(x as i64)
    } else {
        Json::Float(x)
    }
}

fn truth(v: &Json) -> Option<bool> {
    v.as_bool()
}

fn compare(a: &Json, b: &Json) -> Option<Ordering> {
    match (a, b) {
        (Json::Str(x), Json::Str(y)) => Some(x.cmp(y)),
        _ => a.as_f64()?.partial_cmp(&b.as_f64()?),
    }
}

fn compare_op(op: Op, a: &Json, b: &Json) -> Json {
    match op {
        Op::Eq => Json::Bool(a == b),
        Op::Ne => Json::Bool(a != b),
        _ => match compare(a, b) {
            None => Json::Null,
            Some(ord) => Json::Bool(match op {
                Op::Lt => ord == Ordering::Less,
                Op::Le => ord != Ordering::Greater,
                Op::Gt => ord == Ordering::Greater,
                _ => ord != Ordering::Less,
            }),
        },
    }
}

fn arithmetic(op: Op, a: &Json, b: &Json) -> Json {
    if let (Op::Add, Json::Str(x), Json::Str(y)) = (op, a, b) {
        return Json::Str(format!("{x}{y}"));
    }
    if let (Json::Int(x), Json::Int(y)) = (a, b) {
        let exact = match op {
            Op::Add => x.checked_add(*y),
            Op::Sub => x.checked_sub(*y),
            Op::Mul => x.checked_mul(*y),
            // Checked: the smallest integer divided by -1 does not fit.
            Op::Div if x.checked_rem(*y) == Some(0) => x.checked_div(*y),
            Op::Pow if (0..64).contains(y) => x.checked_pow(*y as u32),
            _ => None,
        };
        if let Some(v) = exact {
            return Json::Int(v);
        }
    }
    let (Some(x), Some(y)) = (a.as_f64(), b.as_f64()) else { return Json::Null };
    match op {
        Op::Add => number(x + y),
        Op::Sub => number(x - y),
        Op::Mul => number(x * y),
        Op::Div if y == 0.0 => Json::Null,
        Op::Div => number(x / y),
        Op::Pow => number(x.powf(y)),
        _ => Json::Null,
    }
}

impl Eval<'_, '_> {
    fn spend(&mut self, cost: usize) -> Result<(), FeelError> {
        self.budget = self.budget.checked_sub(cost).ok_or_else(too_much_work)?;
        Ok(())
    }

    /// The cost of holding `v`, checked against the size limits and against
    /// what is left of the budget.
    fn weigh(&self, v: &Json) -> Result<usize, FeelError> {
        let mut total = 0;
        weigh_into(v, &mut total, self.budget)?;
        Ok(total)
    }

    /// Charges for a value that an operation has just produced. The
    /// operation itself has paid one unit already.
    fn charge(&mut self, v: &Json) -> Result<(), FeelError> {
        let cost = self.weigh(v)?;
        self.spend(cost - 1)
    }

    /// The value of a name, of a path into contexts or of a literal index,
    /// without copying what it is taken from: `result.values[1]` must not
    /// cost as much as all of `result`. `None` when the expression is not
    /// of that kind (or the name is unknown); the caller then evaluates it
    /// step by step.
    fn peek(&self, node: &Node) -> Option<&Json> {
        match node {
            Node::Name(name) => {
                self.bound.iter().rev().find(|(n, _)| n == name).map(|(_, v)| v).or_else(|| self.scope.lookup(name))
            }
            Node::Path(base, key) => match self.peek(base)? {
                Json::Obj(map) => Some(map.get(key).unwrap_or(&NULL)),
                Json::Arr(_) => None,
                _ => Some(&NULL),
            },
            Node::Index(base, index) => {
                let Node::Lit(index) = &**index else { return None };
                match (self.peek(base)?, index) {
                    (Json::Arr(items), index) => {
                        let position = index.as_i64()?;
                        let len = items.len() as i64;
                        let zero_based = if position > 0 { position - 1 } else { len + position };
                        Some(if position != 0 && (0..len).contains(&zero_based) {
                            &items[zero_based as usize]
                        } else {
                            &NULL
                        })
                    }
                    (Json::Obj(map), Json::Str(key)) => Some(map.get(key).unwrap_or(&NULL)),
                    _ => Some(&NULL),
                }
            }
            _ => None,
        }
    }

    fn lookup(&self, name: &str) -> Json {
        if let Some((_, v)) = self.bound.iter().rev().find(|(n, _)| n == name) {
            return v.clone();
        }
        self.scope.lookup(name).cloned().unwrap_or(Json::Null)
    }

    fn with_binding<T>(&mut self, name: &str, value: Json, f: impl FnOnce(&mut Self) -> T) -> T {
        self.bound.push((name.to_string(), value));
        let out = f(self);
        self.bound.pop();
        out
    }

    fn eval(&mut self, node: &Node) -> Result<Json, FeelError> {
        self.depth += 1;
        if self.depth > MAX_EVAL_DEPTH {
            return Err(FeelError::new("expression is nested too deeply"));
        }
        let value = self.eval_node(node);
        self.depth -= 1;
        value
    }

    fn eval_node(&mut self, node: &Node) -> Result<Json, FeelError> {
        self.spend(1)?;
        if matches!(node, Node::Name(_) | Node::Path(..) | Node::Index(..)) {
            // Weigh first, copy second: the copy is what costs memory.
            let cost = match self.peek(node) {
                Some(found) => Some(self.weigh(found)?),
                None => None,
            };
            if let Some(cost) = cost {
                self.spend(cost - 1)?;
                return Ok(self.peek(node).cloned().unwrap_or(Json::Null));
            }
        }
        Ok(match node {
            Node::Lit(v) => {
                self.charge(v)?;
                v.clone()
            }
            Node::Name(name) => self.lookup(name),
            Node::Path(base, key) => match self.eval(base)? {
                Json::Obj(m) => m.get(key).cloned().unwrap_or(Json::Null),
                Json::Arr(items) => {
                    let column = Json::Arr(items.iter().map(|i| i.get(key).cloned().unwrap_or(Json::Null)).collect());
                    self.charge(&column)?;
                    column
                }
                _ => Json::Null,
            },
            Node::Index(base, index) => {
                let base = self.eval(base)?;
                self.index(base, index)?
            }
            Node::Neg(inner) => match self.eval(inner)? {
                Json::Int(i) => i.checked_neg().map_or(Json::Null, Json::Int),
                Json::Float(f) => Json::Float(-f),
                _ => Json::Null,
            },
            Node::Bin(Op::And, l, r) => match truth(&self.eval(l)?) {
                Some(false) => Json::Bool(false),
                left => match (left, truth(&self.eval(r)?)) {
                    (_, Some(false)) => Json::Bool(false),
                    (Some(true), Some(true)) => Json::Bool(true),
                    _ => Json::Null,
                },
            },
            Node::Bin(Op::Or, l, r) => match truth(&self.eval(l)?) {
                Some(true) => Json::Bool(true),
                left => match (left, truth(&self.eval(r)?)) {
                    (_, Some(true)) => Json::Bool(true),
                    (Some(false), Some(false)) => Json::Bool(false),
                    _ => Json::Null,
                },
            },
            Node::Bin(op, l, r) => {
                let (a, b) = (self.eval(l)?, self.eval(r)?);
                if let (Op::Add, Json::Str(x), Json::Str(y)) = (op, &a, &b) {
                    // Joining strings is how a short expression grows a
                    // long value: check before the memory is taken.
                    let len = x.len() + y.len();
                    if len > MAX_STRING_BYTES {
                        return Err(too_large());
                    }
                    self.spend(len / 32)?;
                }
                match op {
                    Op::Eq | Op::Ne | Op::Lt | Op::Le | Op::Gt | Op::Ge => compare_op(*op, &a, &b),
                    _ => arithmetic(*op, &a, &b),
                }
            }
            Node::If(cond, then, otherwise) => {
                if truth(&self.eval(cond)?) == Some(true) {
                    self.eval(then)?
                } else {
                    self.eval(otherwise)?
                }
            }
            Node::Between(value, lo, hi) => {
                let (v, lo, hi) = (self.eval(value)?, self.eval(lo)?, self.eval(hi)?);
                match (compare(&v, &lo), compare(&v, &hi)) {
                    (Some(a), Some(b)) => Json::Bool(a != Ordering::Less && b != Ordering::Greater),
                    _ => Json::Null,
                }
            }
            Node::In(value, tests) => {
                let v = self.eval(value)?;
                let mut result = Json::Bool(false);
                for test in tests {
                    match self.test(&v, test)? {
                        Json::Bool(true) => return Ok(Json::Bool(true)),
                        Json::Null => result = Json::Null,
                        _ => {}
                    }
                }
                result
            }
            Node::Range(lo, hi) => match (self.eval(lo)?.as_i64(), self.eval(hi)?.as_i64()) {
                (Some(lo), Some(hi)) => {
                    // The bounds may be any two integers; their distance
                    // need not fit in one.
                    let distance = hi.abs_diff(lo);
                    if distance >= MAX_ITEMS as u64 {
                        return Err(too_large());
                    }
                    self.spend(distance as usize + 1)?;
                    if lo <= hi {
                        Json::Arr((lo..=hi).map(Json::Int).collect())
                    } else {
                        Json::Arr((hi..=lo).rev().map(Json::Int).collect())
                    }
                }
                _ => Json::Null,
            },
            Node::List(items) => Json::Arr(items.iter().map(|i| self.eval(i)).collect::<Result<_, _>>()?),
            Node::Context(entries) => {
                // Later entries may refer to earlier ones, as in FEEL.
                let mut map = Map::new();
                let base = self.bound.len();
                for (key, value) in entries {
                    let v = self.eval(value)?;
                    // The entry is kept twice while the context is built.
                    let cost = self.weigh(&v)?;
                    self.spend(cost)?;
                    self.bound.push((key.clone(), v.clone()));
                    map.insert(key.as_str(), v);
                }
                self.bound.truncate(base);
                Json::Obj(map)
            }
            Node::For(iterations, body) => {
                let mut out = Vec::new();
                self.iterate(iterations, body, &mut out)?;
                Json::Arr(out)
            }
            Node::Quant { every, var, list, cond } => {
                let Json::Arr(items) = self.eval(list)? else { return Ok(Json::Null) };
                let mut unknown = false;
                for item in items {
                    let verdict = self.with_binding(var, item, |me| me.eval(cond))?;
                    match truth(&verdict) {
                        Some(hit) if hit != *every => return Ok(Json::Bool(!*every)),
                        Some(_) => {}
                        None => unknown = true,
                    }
                }
                if unknown {
                    Json::Null
                } else {
                    Json::Bool(*every)
                }
            }
            Node::Call(name, args, at) => {
                let values = args.iter().map(|a| self.eval(a)).collect::<Result<Vec<_>, _>>()?;
                self.spend(values.iter().map(|v| v.as_array().map_or(1, Vec::len)).sum())?;
                let result =
                    call(name, values, &mut self.regex_steps).map_err(|message| FeelError::at(message, *at))?;
                self.charge(&result)?;
                result
            }
        })
    }

    fn iterate(&mut self, iterations: &[(String, Node)], body: &Node, out: &mut Vec<Json>) -> Result<(), FeelError> {
        let Some(((var, source), rest)) = iterations.split_first() else {
            if out.len() >= MAX_ITEMS {
                return Err(too_large());
            }
            out.push(self.eval(body)?);
            return Ok(());
        };
        self.depth += 1;
        if self.depth > MAX_EVAL_DEPTH {
            return Err(FeelError::new("expression is nested too deeply"));
        }
        let items = match self.eval(source)? {
            Json::Arr(items) => items,
            Json::Null => Vec::new(),
            single => vec![single],
        };
        for item in items {
            self.bound.push((var.clone(), item));
            let step = self.iterate(rest, body, out);
            self.bound.pop();
            step?;
        }
        self.depth -= 1;
        Ok(())
    }

    fn test(&mut self, value: &Json, test: &Test) -> Result<Json, FeelError> {
        Ok(match test {
            Test::Range { lo, hi, lo_open, hi_open } => {
                let (lo, hi) = (self.eval(lo)?, self.eval(hi)?);
                match (compare(value, &lo), compare(value, &hi)) {
                    (Some(a), Some(b)) => Json::Bool(
                        (a == Ordering::Greater || (!lo_open && a == Ordering::Equal))
                            && (b == Ordering::Less || (!hi_open && b == Ordering::Equal)),
                    ),
                    _ => Json::Null,
                }
            }
            Test::Cmp(op, rhs) => compare_op(*op, value, &self.eval(rhs)?),
            Test::Value(rhs) => match self.eval(rhs)? {
                Json::Arr(items) => Json::Bool(items.contains(value)),
                other => Json::Bool(&other == value),
            },
        })
    }

    /// `base[index]`: a 1-based position, a context key, or a filter that is
    /// evaluated once per element with `item` (and the element's own keys)
    /// in scope.
    fn index(&mut self, base: Json, index: &Node) -> Result<Json, FeelError> {
        let items = match base {
            Json::Arr(items) => items,
            Json::Obj(map) => {
                return Ok(match self.eval(index)? {
                    Json::Str(key) => map.get(&key).cloned().unwrap_or(Json::Null),
                    _ => Json::Null,
                });
            }
            _ => return Ok(Json::Null),
        };
        if let Some(position) = self.eval(index)?.as_i64() {
            let len = items.len() as i64;
            let zero_based = if position > 0 { position - 1 } else { len + position };
            return Ok(if position != 0 && (0..len).contains(&zero_based) {
                items[zero_based as usize].clone()
            } else {
                Json::Null
            });
        }
        let mut kept = Vec::new();
        for item in items {
            // The item and each of its entries are copied into scope.
            let cost = self.weigh(&item)?;
            self.spend(2 * cost)?;
            let base_len = self.bound.len();
            if let Json::Obj(map) = &item {
                for (k, v) in map.iter() {
                    self.bound.push((k.to_string(), v.clone()));
                }
            }
            self.bound.push(("item".to_string(), item.clone()));
            let verdict = self.eval(index);
            self.bound.truncate(base_len);
            if truth(&verdict?) == Some(true) {
                kept.push(item);
            }
        }
        Ok(Json::Arr(kept))
    }
}

// --------------------------------------------------------------- builtins

/// Treats `f(list)` and `f(a, b, c)` alike, as FEEL's aggregate functions do.
fn spread(args: Vec<Json>) -> Vec<Json> {
    match args.as_slice() {
        [Json::Arr(_)] => match args.into_iter().next() {
            Some(Json::Arr(items)) => items,
            _ => Vec::new(),
        },
        _ => args,
    }
}

fn floats(items: &[Json]) -> Option<Vec<f64>> {
    items.iter().map(Json::as_f64).collect()
}

fn text_of(v: &Json) -> String {
    match v {
        Json::Str(s) => s.clone(),
        Json::Float(f) if f.fract() == 0.0 && f.abs() < 9.0e15 => format!("{}", *f as i64),
        other => other.to_compact(),
    }
}

#[derive(Clone, Copy)]
enum Rounding {
    Up,
    Down,
    HalfUp,
    HalfDown,
    HalfEven,
    Floor,
    Ceiling,
}

fn round_to(value: f64, scale: i64, mode: Rounding) -> Json {
    let factor = 10f64.powi(scale.clamp(-15, 15) as i32);
    let x = tidy(value * factor);
    let rounded = match mode {
        Rounding::Up => x.signum() * x.abs().ceil(),
        Rounding::Down => x.trunc(),
        Rounding::HalfUp => x.signum() * (x.abs() + 0.5).floor(),
        Rounding::HalfDown => x.signum() * (x.abs() - 0.5).ceil(),
        Rounding::HalfEven => {
            let floor = x.floor();
            let diff = x - floor;
            if diff > 0.5 || (diff == 0.5 && floor % 2.0 != 0.0) {
                floor + 1.0
            } else {
                floor
            }
        }
        Rounding::Floor => x.floor(),
        Rounding::Ceiling => x.ceil(),
    };
    number(rounded / factor)
}

/// Compiles a pattern given to a function. Compiling is charged to the
/// evaluation's step budget like matching: a short pattern can expand to
/// a large program, and a loop can ask for it many times.
fn regex(pattern: &Json, steps: &mut usize) -> Result<Option<Regex>, String> {
    let Some(pattern) = pattern.as_str() else { return Ok(None) };
    let compiled = Regex::new(pattern).map_err(|e| e.to_string())?;
    *steps = steps
        .checked_sub(compiled.size())
        .ok_or("regular expression: pattern is too expensive to evaluate on this input")?;
    Ok(Some(compiled))
}

/// The items of `lists` in order, each distinct value once. Values are
/// grouped by fingerprint, so this does not compare every pair.
fn distinct<'v>(lists: impl Iterator<Item = &'v Vec<Json>>) -> Vec<Json> {
    let state = std::collections::hash_map::RandomState::new();
    let mut seen: std::collections::HashMap<u64, Vec<usize>> = std::collections::HashMap::new();
    let mut out: Vec<Json> = Vec::new();
    for item in lists.flatten() {
        let alike = seen.entry(item.fingerprint(&state)).or_default();
        if !alike.iter().any(|i| out[*i] == *item) {
            alike.push(out.len());
            out.push(item.clone());
        }
    }
    out
}

fn call(name: &str, args: Vec<Json>, regex_steps: &mut usize) -> Result<Json, String> {
    let arity = |range: std::ops::RangeInclusive<usize>| -> Result<(), String> {
        if range.contains(&args.len()) {
            Ok(())
        } else if range.start() == range.end() {
            Err(format!("{name}() takes {} argument(s), got {}", range.start(), args.len()))
        } else {
            Err(format!("{name}() takes {} to {} arguments, got {}", range.start(), range.end(), args.len()))
        }
    };
    let arg = |i: usize| args.get(i).unwrap_or(&Json::Null);
    let scale = |i: usize| args.get(i).and_then(Json::as_i64).unwrap_or(0);
    let rounding = |mode: Rounding| arg(0).as_f64().map_or(Json::Null, |x| round_to(x, scale(1), mode));
    let chars = |i: usize| arg(i).as_str().map(|s| s.chars().collect::<Vec<char>>());

    Ok(match name {
        "string" => {
            arity(1..=1)?;
            if arg(0).is_null() {
                Json::Null
            } else {
                Json::Str(text_of(arg(0)))
            }
        }
        "number" => {
            arity(1..=1)?;
            match arg(0) {
                Json::Str(s) => s.trim().parse::<f64>().ok().map_or(Json::Null, number),
                n if n.is_number() => n.clone(),
                _ => Json::Null,
            }
        }
        "not" => {
            arity(1..=1)?;
            truth(arg(0)).map_or(Json::Null, |b| Json::Bool(!b))
        }
        "is defined" => {
            arity(1..=1)?;
            Json::Bool(!arg(0).is_null())
        }
        "is empty" => {
            arity(1..=1)?;
            match arg(0) {
                Json::Arr(a) => Json::Bool(a.is_empty()),
                Json::Str(s) => Json::Bool(s.is_empty()),
                Json::Obj(m) => Json::Bool(m.is_empty()),
                Json::Null => Json::Bool(true),
                _ => Json::Bool(false),
            }
        }
        "get or else" => {
            arity(2..=2)?;
            if arg(0).is_null() {
                arg(1).clone()
            } else {
                arg(0).clone()
            }
        }
        "abs" => {
            arity(1..=1)?;
            match arg(0) {
                Json::Int(i) => i.checked_abs().map_or(Json::Null, Json::Int),
                Json::Float(f) => Json::Float(f.abs()),
                _ => Json::Null,
            }
        }
        "floor" => {
            arity(1..=2)?;
            rounding(Rounding::Floor)
        }
        "ceiling" => {
            arity(1..=2)?;
            rounding(Rounding::Ceiling)
        }
        "round" | "round half up" => {
            arity(1..=2)?;
            rounding(Rounding::HalfUp)
        }
        "round half down" => {
            arity(1..=2)?;
            rounding(Rounding::HalfDown)
        }
        "round up" => {
            arity(1..=2)?;
            rounding(Rounding::Up)
        }
        "round down" => {
            arity(1..=2)?;
            rounding(Rounding::Down)
        }
        "decimal" => {
            arity(2..=2)?;
            rounding(Rounding::HalfEven)
        }
        "min" | "max" => {
            let items = spread(args);
            let mut best: Option<&Json> = None;
            for item in &items {
                best = match best {
                    None => Some(item),
                    Some(b) => match compare(item, b) {
                        None => return Ok(Json::Null),
                        Some(Ordering::Less) if name == "min" => Some(item),
                        Some(Ordering::Greater) if name == "max" => Some(item),
                        _ => Some(b),
                    },
                };
            }
            best.cloned().unwrap_or(Json::Null)
        }
        "sum" | "product" | "mean" | "median" | "stddev" => {
            let Some(mut xs) = floats(&spread(args)) else { return Ok(Json::Null) };
            if xs.is_empty() {
                return Ok(Json::Null);
            }
            let n = xs.len() as f64;
            match name {
                "sum" => number(xs.iter().sum()),
                "product" => number(xs.iter().product()),
                "mean" => number(xs.iter().sum::<f64>() / n),
                "median" => {
                    xs.sort_by(|a, b| a.partial_cmp(b).unwrap_or(Ordering::Equal));
                    let mid = xs.len() / 2;
                    number(if xs.len() % 2 == 1 { xs[mid] } else { (xs[mid - 1] + xs[mid]) / 2.0 })
                }
                _ => {
                    if xs.len() < 2 {
                        return Ok(Json::Null);
                    }
                    let mean = xs.iter().sum::<f64>() / n;
                    number((xs.iter().map(|x| (x - mean).powi(2)).sum::<f64>() / (n - 1.0)).sqrt())
                }
            }
        }
        "count" => {
            arity(1..=1)?;
            arg(0).as_array().map_or(Json::Null, |a| Json::Int(a.len() as i64))
        }
        "sqrt" => {
            arity(1..=1)?;
            arg(0).as_f64().filter(|x| *x >= 0.0).map_or(Json::Null, |x| number(x.sqrt()))
        }
        "log" => {
            arity(1..=1)?;
            arg(0).as_f64().filter(|x| *x > 0.0).map_or(Json::Null, |x| number(x.ln()))
        }
        "exp" => {
            arity(1..=1)?;
            arg(0).as_f64().map_or(Json::Null, |x| number(x.exp()))
        }
        "modulo" => {
            arity(2..=2)?;
            match (arg(0).as_f64(), arg(1).as_f64()) {
                (Some(a), Some(b)) if b != 0.0 => number(a - b * (a / b).floor()),
                _ => Json::Null,
            }
        }
        "odd" | "even" => {
            arity(1..=1)?;
            arg(0).as_i64().map_or(Json::Null, |i| Json::Bool((i % 2 != 0) == (name == "odd")))
        }
        "string length" => {
            arity(1..=1)?;
            chars(0).map_or(Json::Null, |c| Json::Int(c.len() as i64))
        }
        "substring" => {
            arity(2..=3)?;
            let (Some(text), Some(start)) = (chars(0), arg(1).as_i64()) else { return Ok(Json::Null) };
            let len = text.len() as i64;
            let from = if start > 0 { start - 1 } else { len + start };
            if start == 0 || !(0..len).contains(&from) {
                return Ok(Json::Null);
            }
            let count = args.get(2).and_then(Json::as_i64).unwrap_or(len).max(0);
            let to = from.saturating_add(count).min(len);
            Json::Str(text[from as usize..to as usize].iter().collect())
        }
        "upper case" => {
            arity(1..=1)?;
            arg(0).as_str().map_or(Json::Null, |s| Json::Str(s.to_uppercase()))
        }
        "lower case" => {
            arity(1..=1)?;
            arg(0).as_str().map_or(Json::Null, |s| Json::Str(s.to_lowercase()))
        }
        "trim" => {
            arity(1..=1)?;
            arg(0).as_str().map_or(Json::Null, |s| Json::Str(s.trim().to_string()))
        }
        "contains" | "starts with" | "ends with" | "substring before" | "substring after" => {
            arity(2..=2)?;
            let (Some(text), Some(part)) = (arg(0).as_str(), arg(1).as_str()) else { return Ok(Json::Null) };
            match name {
                "contains" => Json::Bool(text.contains(part)),
                "starts with" => Json::Bool(text.starts_with(part)),
                "ends with" => Json::Bool(text.ends_with(part)),
                "substring before" => Json::Str(text.find(part).map_or("", |i| &text[..i]).to_string()),
                _ => Json::Str(text.find(part).map_or("", |i| &text[i + part.len()..]).to_string()),
            }
        }
        "matches" => {
            arity(2..=2)?;
            match (arg(0).as_str(), regex(arg(1), regex_steps)?) {
                (Some(text), Some(re)) => Json::Bool(re.is_match_within(text, regex_steps).map_err(|e| e.to_string())?),
                _ => Json::Null,
            }
        }
        "replace" => {
            arity(3..=3)?;
            match (arg(0).as_str(), regex(arg(1), regex_steps)?, arg(2).as_str()) {
                (Some(text), Some(re), Some(with)) => Json::Str(
                    re.replace_all_within(text, with, regex_steps, MAX_STRING_BYTES).map_err(|e| e.to_string())?,
                ),
                _ => Json::Null,
            }
        }
        "split" => {
            arity(2..=2)?;
            match (arg(0).as_str(), regex(arg(1), regex_steps)?) {
                (Some(text), Some(re)) => Json::Arr(
                    re.split_within(text, regex_steps, MAX_ITEMS)
                        .map_err(|e| e.to_string())?
                        .into_iter()
                        .map(Json::Str)
                        .collect(),
                ),
                _ => Json::Null,
            }
        }
        "string join" => {
            arity(1..=2)?;
            let Some(items) = arg(0).as_array() else { return Ok(Json::Null) };
            let separator = args.get(1).and_then(Json::as_str).unwrap_or("");
            let parts: Vec<String> = items.iter().filter(|i| !i.is_null()).map(text_of).collect();
            // Many parts times a long separator is more than either.
            let joined = parts.iter().map(String::len).sum::<usize>()
                + separator.len().saturating_mul(parts.len().saturating_sub(1));
            if joined > MAX_STRING_BYTES {
                return Err("string join() would build a string that is too large".into());
            }
            Json::Str(parts.join(separator))
        }
        "list contains" => {
            arity(2..=2)?;
            arg(0).as_array().map_or(Json::Null, |a| Json::Bool(a.contains(arg(1))))
        }
        "append" => {
            let mut it = args.into_iter();
            match it.next() {
                Some(Json::Arr(mut list)) => {
                    list.extend(it);
                    Json::Arr(list)
                }
                _ => Json::Null,
            }
        }
        "concatenate" | "union" => {
            let Some(lists) = args.iter().map(Json::as_array).collect::<Option<Vec<_>>>() else {
                return Ok(Json::Null);
            };
            if name == "concatenate" {
                Json::Arr(lists.into_iter().flatten().cloned().collect())
            } else {
                Json::Arr(distinct(lists.into_iter()))
            }
        }
        "distinct values" => {
            arity(1..=1)?;
            let Some(items) = arg(0).as_array() else { return Ok(Json::Null) };
            Json::Arr(distinct(std::iter::once(items)))
        }
        "insert before" => {
            arity(3..=3)?;
            match (arg(0).as_array(), arg(1).as_i64()) {
                (Some(items), Some(pos)) if pos >= 1 && pos as usize <= items.len() + 1 => {
                    let mut out = items.clone();
                    out.insert(pos as usize - 1, arg(2).clone());
                    Json::Arr(out)
                }
                _ => Json::Null,
            }
        }
        "remove" => {
            arity(2..=2)?;
            match (arg(0).as_array(), arg(1).as_i64()) {
                (Some(items), Some(pos)) if pos >= 1 && pos as usize <= items.len() => {
                    let mut out = items.clone();
                    out.remove(pos as usize - 1);
                    Json::Arr(out)
                }
                _ => Json::Null,
            }
        }
        "reverse" => {
            arity(1..=1)?;
            arg(0).as_array().map_or(Json::Null, |a| Json::Arr(a.iter().rev().cloned().collect()))
        }
        "index of" => {
            arity(2..=2)?;
            arg(0).as_array().map_or(Json::Null, |a| {
                Json::Arr(
                    a.iter().enumerate().filter(|(_, v)| *v == arg(1)).map(|(i, _)| Json::Int(i as i64 + 1)).collect(),
                )
            })
        }
        "flatten" => {
            arity(1..=1)?;
            fn flat(v: &Json, out: &mut Vec<Json>) {
                match v {
                    Json::Arr(items) => items.iter().for_each(|i| flat(i, out)),
                    other => out.push(other.clone()),
                }
            }
            if arg(0).as_array().is_none() {
                return Ok(Json::Null);
            }
            let mut out = Vec::new();
            flat(arg(0), &mut out);
            Json::Arr(out)
        }
        "sort" => {
            if args.len() != 1 {
                return Err("sort() takes one list; ordering functions are not supported".into());
            }
            let Some(items) = arg(0).as_array() else { return Ok(Json::Null) };
            let mut out = items.clone();
            let mut comparable = true;
            out.sort_by(|a, b| {
                compare(a, b).unwrap_or_else(|| {
                    comparable = false;
                    Ordering::Equal
                })
            });
            if comparable {
                Json::Arr(out)
            } else {
                Json::Null
            }
        }
        "sublist" => {
            arity(2..=3)?;
            let (Some(items), Some(start)) = (arg(0).as_array(), arg(1).as_i64()) else { return Ok(Json::Null) };
            let len = items.len() as i64;
            let from = if start > 0 { start - 1 } else { len + start };
            if start == 0 || !(0..len).contains(&from) {
                return Ok(Json::Null);
            }
            let count = args.get(2).and_then(Json::as_i64).unwrap_or(len).max(0);
            let to = from.saturating_add(count).min(len);
            Json::Arr(items[from as usize..to as usize].to_vec())
        }
        "last" => {
            arity(1..=1)?;
            arg(0).as_array().and_then(|a| a.last()).cloned().unwrap_or(Json::Null)
        }
        "all" | "any" => {
            let items = spread(args);
            let want = name == "any";
            let mut unknown = false;
            for item in &items {
                match truth(item) {
                    Some(b) if b == want => return Ok(Json::Bool(want)),
                    Some(_) => {}
                    None => unknown = true,
                }
            }
            if unknown {
                Json::Null
            } else {
                Json::Bool(!want)
            }
        }
        "get value" => {
            arity(2..=2)?;
            match (arg(0), arg(1).as_str()) {
                (Json::Obj(m), Some(key)) => m.get(key).cloned().unwrap_or(Json::Null),
                _ => Json::Null,
            }
        }
        "get entries" => {
            arity(1..=1)?;
            arg(0).as_object().map_or(Json::Null, |m| {
                Json::Arr(
                    m.iter()
                        .map(|(k, v)| {
                            let mut entry = Map::new();
                            entry.insert("key", Json::Str(k.to_string()));
                            entry.insert("value", v.clone());
                            Json::Obj(entry)
                        })
                        .collect(),
                )
            })
        }
        "keys" => {
            arity(1..=1)?;
            arg(0).as_object().map_or(Json::Null, |m| Json::Arr(m.keys().map(Json::from).collect()))
        }
        "context put" => {
            arity(3..=3)?;
            match (arg(0), arg(1).as_str()) {
                (Json::Obj(m), Some(key)) => {
                    let mut out = m.clone();
                    out.insert(key, arg(2).clone());
                    Json::Obj(out)
                }
                _ => Json::Null,
            }
        }
        "context merge" => {
            let mut out = Map::new();
            for ctx in &spread(args) {
                let Some(m) = ctx.as_object() else { return Ok(Json::Null) };
                out.merge(m);
            }
            Json::Obj(out)
        }
        "now" => {
            arity(0..=0)?;
            Json::Str(crate::time::Timestamp::now().to_rfc3339())
        }
        "today" => {
            arity(0..=0)?;
            Json::Str(crate::time::Timestamp::now().date_string())
        }
        "uuid" => {
            arity(0..=0)?;
            Json::Str(crate::crypto::uuid4())
        }
        "random number" => {
            arity(0..=0)?;
            let bytes = crate::crypto::random_bytes(8);
            let mut raw = [0u8; 8];
            raw.copy_from_slice(&bytes);
            Json::Float((u64::from_le_bytes(raw) >> 11) as f64 / (1u64 << 53) as f64)
        }
        other => return Err(format!("unknown function '{other}'")),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn vars() -> Map {
        match Json::parse(
            r#"{
                "amount": 1200, "ratio": 0.25, "name": "LiPF6", "approved": true, "nothing": null,
                "values": [3, 1, 2],
                "result": {"conductivity": {"values": [0.6, 0.7], "meta": {"success": true, "rating": 4}}},
                "cells": [{"id": "a", "ok": true, "cap": 2.1}, {"id": "b", "ok": false, "cap": 1.4},
                          {"id": "c", "ok": true, "cap": 1.9}]
            }"#,
        )
        .unwrap()
        {
            Json::Obj(m) => m,
            _ => unreachable!(),
        }
    }

    fn ev(source: &str) -> Json {
        let v = vars();
        evaluate(source, &Scope::new().layer(&v)).unwrap_or_else(|e| panic!("{source}: {e}"))
    }

    fn j(text: &str) -> Json {
        Json::parse(text).unwrap()
    }

    #[test]
    fn arithmetic_is_decimal_friendly() {
        assert_eq!(ev("1 + 2 * 3"), j("7"));
        assert_eq!(ev("(1 + 2) * 3"), j("9"));
        assert_eq!(ev("0.1 + 0.2 = 0.3"), j("true"));
        assert_eq!(ev("7 / 2"), j("3.5"));
        assert!(matches!(ev("6 / 3"), Json::Int(2)));
        assert_eq!(ev("2 ** 10"), j("1024"));
        assert_eq!(ev("-amount + 200"), j("-1000"));
        assert_eq!(ev("1 / 0"), Json::Null);
        assert_eq!(ev(r#""a" + "b""#), j(r#""ab""#));
        assert_eq!(ev(r#""a" + 1"#), Json::Null);
        assert_eq!(ev("amount * ratio"), j("300"));
    }

    #[test]
    fn comparison_and_three_valued_logic() {
        assert_eq!(ev("amount > 1000 and approved"), j("true"));
        assert_eq!(ev("amount >= 1200 and amount <= 1200"), j("true"));
        assert_eq!(ev("nothing > 1"), Json::Null);
        assert_eq!(ev("nothing = null"), j("true"));
        assert_eq!(ev("missing = null"), j("true"));
        assert_eq!(ev("false and nothing"), j("false"));
        assert_eq!(ev("true and nothing"), Json::Null);
        assert_eq!(ev("true or nothing"), j("true"));
        assert_eq!(ev("not(approved)"), j("false"));
        assert_eq!(ev(r#"name = "LiPF6""#), j("true"));
        assert_eq!(ev(r#"name != "LiPF6""#), j("false"));
        assert_eq!(ev(r#""abc" < "abd""#), j("true"));
        assert_eq!(ev("amount == 1200 && !false || false"), j("true"));
    }

    #[test]
    fn paths_indexes_and_filters() {
        assert_eq!(ev("result.conductivity.values[1]"), j("0.6"));
        assert_eq!(ev("result.conductivity.values[-1]"), j("0.7"));
        assert_eq!(ev("result.conductivity.values[3]"), Json::Null);
        assert_eq!(ev("result.conductivity.meta.success"), j("true"));
        assert_eq!(ev("result.missing.deeper"), Json::Null);
        assert_eq!(ev("cells.id"), j(r#"["a","b","c"]"#));
        assert_eq!(ev("cells[item.ok].id"), j(r#"["a","c"]"#));
        assert_eq!(ev("cells[cap > 1.5 and ok].id"), j(r#"["a","c"]"#));
        assert_eq!(ev("count(cells[ok = false])"), j("1"));
        assert_eq!(ev(r#"result["conductivity"].meta.rating"#), j("4"));
    }

    #[test]
    fn conditionals_loops_and_quantifiers() {
        assert_eq!(ev(r#"if amount > 1000 then "review" else "auto""#), j(r#""review""#));
        assert_eq!(ev(r#"if nothing then 1 else 2"#), j("2"));
        assert_eq!(ev("for x in values return x * 2"), j("[6,2,4]"));
        assert_eq!(ev("for i in 1..3 return i * i"), j("[1,4,9]"));
        assert_eq!(ev("for a in [1,2], b in [10,20] return a + b"), j("[11,21,12,22]"));
        assert_eq!(ev("some c in cells satisfies c.cap > 2"), j("true"));
        assert_eq!(ev("every c in cells satisfies c.ok"), j("false"));
        assert_eq!(ev("amount between 1000 and 1500"), j("true"));
        assert_eq!(ev("amount in [1000..1200]"), j("true"));
        assert_eq!(ev("amount in [1000..1200)"), j("false"));
        assert_eq!(ev("amount in (1000..1200]"), j("true"));
        assert_eq!(ev(r#"name in ["LiPF6", "LiTFSI"]"#), j("true"));
        assert_eq!(ev("amount in (< 100, > 1000)"), j("true"));
        assert_eq!(ev("2 in (1, 2, 3)"), j("true"));
        assert_eq!(ev("5 in (1 + 4)"), j("true"));
    }

    #[test]
    fn literals_build_request_parameters() {
        let out = ev(r#"{formulation: [{chemical: {SMILES: "CO", InChIKey: name}, fraction: ratio * 2}],
                        "temperature": 298.15, doubled: temperature * 2}"#);
        assert_eq!(
            out,
            j(r#"{"formulation":[{"chemical":{"SMILES":"CO","InChIKey":"LiPF6"},"fraction":0.5}],
                  "temperature":298.15,"doubled":596.3}"#)
        );
        assert_eq!(ev("[]"), j("[]"));
        assert_eq!(ev("{}"), j("{}"));
    }

    #[test]
    fn builtin_functions() {
        assert_eq!(ev("count(values)"), j("3"));
        assert_eq!(ev("sum(values)"), j("6"));
        assert_eq!(ev("min(values)"), j("1"));
        assert_eq!(ev("max(1, 5, 2)"), j("5"));
        assert_eq!(ev("mean(result.conductivity.values)"), j("0.65"));
        assert_eq!(ev("median([4, 1, 3, 2])"), j("2.5"));
        assert_eq!(ev("round half up(2.675, 2)"), j("2.68"));
        assert_eq!(ev("decimal(2.5, 0)"), j("2"));
        assert_eq!(ev("round down(-1.7)"), j("-1"));
        assert_eq!(ev("floor(1.7)"), j("1"));
        assert_eq!(ev("ceiling(1.2)"), j("2"));
        assert_eq!(ev("modulo(-7, 3)"), j("2"));
        assert_eq!(ev("sort(values)"), j("[1,2,3]"));
        assert_eq!(ev("append(values, 9)"), j("[3,1,2,9]"));
        assert_eq!(ev("concatenate([1], [2, 3])"), j("[1,2,3]"));
        assert_eq!(ev("distinct values([1, 2, 1])"), j("[1,2]"));
        assert_eq!(ev("list contains(values, 2)"), j("true"));
        assert_eq!(ev("index of([1,2,1], 1)"), j("[1,3]"));
        assert_eq!(ev("sublist(values, 2, 1)"), j("[1]"));
        assert_eq!(ev("flatten([[1, [2]], 3])"), j("[1,2,3]"));
        assert_eq!(ev(r#"string length("héllo")"#), j("5"));
        assert_eq!(ev(r#"substring("battery", 4)"#), j(r#""tery""#));
        assert_eq!(ev(r#"substring("battery", 1, 3)"#), j(r#""bat""#));
        assert_eq!(ev(r#"upper case(name)"#), j(r#""LIPF6""#));
        assert_eq!(ev(r#"contains(name, "PF")"#), j("true"));
        assert_eq!(ev(r#"starts with(name, "Li") and ends with(name, "6")"#), j("true"));
        assert_eq!(ev(r#"matches(name, "^Li[A-Z]+\\d$")"#), j("true"));
        assert_eq!(ev(r#"replace("a-b-c", "-", "+")"#), j(r#""a+b+c""#));
        assert_eq!(ev(r#"split("a, b,c", ",\\s*")"#), j(r#"["a","b","c"]"#));
        assert_eq!(ev(r#"string join(["a","b"], "/")"#), j(r#""a/b""#));
        assert_eq!(ev(r#"string(amount) + " mL""#), j(r#""1200 mL""#));
        assert_eq!(ev(r#"number("2.5") * 2"#), j("5"));
        assert_eq!(ev("is defined(amount) and not(is defined(missing))"), j("true"));
        assert_eq!(ev("get or else(missing, 7)"), j("7"));
        assert_eq!(ev(r#"get value(result.conductivity.meta, "rating")"#), j("4"));
        assert_eq!(ev(r#"context put({a: 1}, "b", 2)"#), j(r#"{"a":1,"b":2}"#));
        assert_eq!(ev("context merge({a: 1}, {a: 2, b: 3})"), j(r#"{"a":2,"b":3}"#));
        assert_eq!(ev("all(for c in cells return c.cap > 1)"), j("true"));
        assert_eq!(ev("string length(uuid())"), j("36"));
        assert_eq!(ev("random number() < 1"), j("true"));
        assert_eq!(ev("string length(today())"), j("10"));
    }

    #[test]
    fn later_layers_shadow_earlier_ones() {
        let base = vars();
        let mut local = Map::new();
        local.insert("amount", Json::Int(5));
        let scope = Scope::new().layer(&base).layer(&local);
        assert_eq!(evaluate("amount + ratio", &scope).unwrap(), j("5.25"));
    }

    #[test]
    fn attributes_follow_the_zeebe_convention() {
        let v = vars();
        let scope = Scope::new().layer(&v);
        assert_eq!(evaluate_attribute("= amount / 2", &scope).unwrap(), j("600"));
        assert_eq!(evaluate_attribute("lab-managers", &scope).unwrap(), j(r#""lab-managers""#));
        assert_eq!(evaluate_condition("${amount > 1000}", &scope).unwrap(), j("true"));
        assert_eq!(evaluate_condition("amount > 1000", &scope).unwrap(), j("true"));
        assert!(check_attribute("= 1 +").is_err());
        assert!(check_attribute("1 +").is_ok());
    }

    #[test]
    fn syntax_errors_carry_a_position() {
        for bad in ["1 +", "(1", "foo(1)", "[1, 2", "{a 1}", "if x then 1", "1 2", "x in", "\"open", "a ? b"] {
            let err = parse(bad).unwrap_err();
            assert!(err.position.is_some(), "{bad}: {err}");
        }
        assert!(parse("unknownfn(1)").unwrap_err().message.contains("unknown function"));
        assert!(evaluate("count(1, 2)", &Scope::new()).unwrap_err().message.contains("takes 1"));
    }

    #[test]
    fn deep_and_long_expressions_are_refused_without_overflowing_the_stack() {
        // Each of these recursed once per repetition somewhere: in the
        // parser, in the evaluator or when the parsed tree was dropped. A
        // stack overflow cannot be caught; it ends the process. The old
        // limit was at about ten thousand repetitions.
        let n = 100_000;
        let wrap = |open: &str, core: &str, close: &str| open.repeat(n) + core + &close.repeat(n);
        let variables = (0..n).map(|i| format!("v{i} in [1]")).collect::<Vec<_>>().join(", ");
        let sources = [
            wrap("-", "1", ""),
            wrap("!", "true", ""),
            wrap("", "1", "+1"),
            wrap("", "1", "-1"),
            wrap("", "1", "*1"),
            wrap("", "1", "**1"),
            wrap("", "a", ".b"),
            wrap("", "a", "[1]"),
            wrap("", "a", "[b]"),
            wrap("", "true", " and true"),
            wrap("", "true", " or true"),
            wrap("(", "1", ")"),
            wrap("[", "1", "]"),
            wrap("{a:", "1", "}"),
            wrap("not(", "true", ")"),
            wrap("if 1 then 1 else ", "1", ""),
            wrap("for x in ", "[1]", " return 1"),
            wrap("1 in (", "1", ")"),
            wrap("1 = (", "1", ")"),
            format!("for {variables} return 1"),
            format!("-(-(-(-({})))))", wrap("", "1", "+1")),
        ];
        for source in &sources {
            let shown: String = source.chars().take(24).collect();
            let err = evaluate(source, &Scope::new()).expect_err(&shown);
            assert!(err.message.contains("nested too deeply"), "{shown}: {err}");
            assert!(check_attribute(&format!("={source}")).is_err());
        }
    }

    #[test]
    fn expressions_at_the_height_limit_still_work() {
        // What is accepted must also be evaluated and dropped safely. Run on
        // a thread with a small stack so that a frame that grows shows here.
        let work = || {
            let v = vars();
            let scope = Scope::new().layer(&v);
            let links = MAX_HEIGHT - 2;
            let sum = "1".to_string() + &"+1".repeat(links);
            assert_eq!(evaluate(&sum, &scope).unwrap(), Json::Int(links as i64 + 1));
            assert!(evaluate(&(sum + "+1+1+1"), &scope).is_err());
            let path = "result".to_string() + &".x".repeat(links);
            assert_eq!(evaluate(&path, &scope).unwrap(), Json::Null);
            let index = "cells".to_string() + &"[item.ok or true]".repeat(MAX_HEIGHT - 5);
            assert_eq!(evaluate(&format!("count({index})"), &scope).unwrap(), Json::Int(3));
            let minus = "-".repeat(links) + "1";
            assert_eq!(evaluate(&minus, &scope).unwrap(), Json::Int(1));
            let nested = "[".repeat(110) + "1" + &"]".repeat(110);
            assert!(evaluate(&nested, &scope).is_ok());
            let lazy = "if false then 0 else ".repeat(110) + "7";
            assert_eq!(evaluate(&lazy, &scope).unwrap(), Json::Int(7));
            // A long list or sum of short terms is not tall.
            let wide = format!("sum([{}])", vec!["amount.x + a.b.c[1] * 2"; 2000].join(", "));
            assert!(evaluate(&wide, &scope).is_ok());
            let chained = vec!["(1 + 2 * 3 - cells[1].cap)"; 150].join(" + ");
            assert!(evaluate(&chained, &scope).is_ok());
        };
        std::thread::Builder::new().stack_size(1 << 20).spawn(work).unwrap().join().unwrap();
    }

    #[test]
    fn expressions_nested_behind_a_closed_primary_are_counted_too() {
        // Found by fuzzing: each index starts an expression of its own
        // after its primary is closed, so the nesting went uncounted.
        let scope = Scope::new();
        for shown in [
            "a".to_string() + &"[a".repeat(50_000),
            "sum(items".to_string() + &"[tems".repeat(20_000),
            "1".to_string() + &" in (1".repeat(50_000),
            "x".to_string() + &" between (x".repeat(50_000),
            "a".to_string() + &"[a".repeat(5_000) + &"]".repeat(5_000),
            "f(".repeat(50_000),
            "{a: ".repeat(50_000),
            "if x then ".repeat(50_000),
            "for i in ".repeat(50_000),
            "some i in ".repeat(50_000),
            "not(".repeat(50_000),
        ] {
            // Any refusal will do; what matters is that there is an answer.
            assert!(evaluate(&shown, &scope).is_err(), "{}", &shown[..40]);
        }
        let fine = "a".to_string() + &"[a".repeat(60) + &"]".repeat(60);
        assert!(parse(&fine).is_ok());
    }

    #[test]
    fn nested_tests_do_not_multiply_the_parsing() {
        // Each `in [` made the parser read what follows three times.
        let source = "1 in [(".repeat(40) + "1" + &")]".repeat(40);
        let err = parse(&source).unwrap_err();
        assert!(err.message.contains("too intricate"), "{err}");
        assert!(parse(&("1 in [(".repeat(6) + "1" + &")]".repeat(6))).is_ok());
        assert_eq!(ev("1 in [2 in [3 in [3]], true]"), j("false"));
        assert_eq!(ev("true in [2 in [3 in [3], 2]]"), j("true"));
    }

    #[test]
    fn values_are_charged_by_size_and_capped() {
        let scope = Scope::new();
        // Doubling a string in every entry: 16 bytes become a gibibyte in
        // 26 steps. It must fail long before the memory is taken.
        let doubling = |start: &str, step: &dyn Fn(usize) -> String, n: usize| {
            let mut entries = vec![format!("v0: {start}")];
            entries.extend((1..=n).map(|i| format!("v{i}: {}", step(i))));
            format!("{{{}}}.v{n}", entries.join(", "))
        };
        let strings = doubling("\"0123456789abcdef\"", &|i| format!("v{0} + v{0}", i - 1), 26);
        let err = evaluate(&format!("string length({strings})"), &scope).unwrap_err();
        assert!(err.message.contains("too large") || err.message.contains("too much work"), "{err}");
        let lists = doubling("[1]", &|i| format!("[v{0}, v{0}]", i - 1), 30);
        assert!(evaluate(&format!("count(flatten({lists}))"), &scope).is_err());
        let appended = doubling("[1]", &|i| format!("concatenate(v{0}, v{0})", i - 1), 30);
        assert!(evaluate(&appended, &scope).is_err());
        // A few doublings are fine.
        assert_eq!(
            evaluate(&format!("string length({})", doubling("\"ab\"", &|i| format!("v{0} + v{0}", i - 1), 10)), &scope),
            Ok(j("2048"))
        );

        // Functions that multiply their input.
        for source in [
            r#"string join(for i in 1..50000 return "", {a: "0123456789abcdef", b: a+a, c: b+b, d: c+c, e: d+d}.e)"#,
            r#"replace({a: "aaaaaaaaaaaaaaaa", b: a+a, c: b+b, d: c+c, e: d+d, f: e+e, g: f+f, h: g+g}.h, "", {a: "aaaaaaaaaaaaaaaa", b: a+a, c: b+b, d: c+c, e: d+d, f: e+e, g: f+f, h: g+g}.h)"#,
            "for i in 1..200000 return i",
            "for i in -9223372036854775807..9223372036854775807 return i",
            "for i in 9223372036854775807..-9223372036854775807 return i",
            "for a in 1..400, b in 1..400 return [a, b]",
        ] {
            let err = evaluate(source, &scope).unwrap_err();
            let expected = ["too large", "too long", "too much work"];
            assert!(expected.iter().any(|e| err.message.contains(e)), "{source}: {err}");
        }

        // Reading one field of a large variable costs the field, not the
        // variable; copying the variable costs its size.
        let mut big = Map::new();
        big.insert("values", Json::Arr((0..90_000).map(Json::Int).collect()));
        big.insert("label", Json::from("x"));
        let mut outer = Map::new();
        outer.insert("result", Json::Obj(big));
        let scope = Scope::new().layer(&outer);
        let cheap =
            "result.values[1] + result.values[-1] + result[\"values\"][2] + count([result.label, result.label])";
        assert_eq!(evaluate(cheap, &scope), Ok(j("90002")));
        assert_eq!(evaluate("count(result.values)", &scope), Ok(j("90000")));
        assert!(evaluate("[result, result, result]", &scope).unwrap_err().message.contains("too much work"));
        let mut huge = Map::new();
        huge.insert("values", Json::Arr((0..150_000).map(Json::Int).collect()));
        huge.insert("text", Json::Str("x".repeat(MAX_STRING_BYTES + 1)));
        let scope = Scope::new().layer(&huge);
        assert!(evaluate("count(values)", &scope).unwrap_err().message.contains("too large"));
        assert!(evaluate("string length(text)", &scope).unwrap_err().message.contains("too large"));
        assert_eq!(evaluate("values[150000]", &scope), Ok(j("149999")));
    }

    #[test]
    fn integer_corner_cases_do_not_panic() {
        assert_eq!(ev("(-9223372036854775807 - 1) / -1"), Json::Float(9.22337203685478e18));
        assert_eq!(ev("-(-9223372036854775807 - 1)"), Json::Null);
        assert_eq!(ev("abs(-9223372036854775807 - 1)"), Json::Null);
        assert_eq!(ev("7 / 0"), Json::Null);
        assert_eq!(ev(r#"substring("battery", 2, 9223372036854775807)"#), j(r#""attery""#));
        assert_eq!(ev("sublist([1,2,3], 2, 9223372036854775807)"), j("[2,3]"));
        assert_eq!(ev("for i in 3..1 return i"), j("[3,2,1]"));
        assert_eq!(ev("union([1, 2.0, \"a\"], [2, 1.0, \"a\", {b: 1}], [{b: 1.0}])"), j(r#"[1,2.0,"a",{"b":1}]"#));
        assert_eq!(ev("distinct values([[1], [1.0], [2], [1]])"), j("[[1],[2]]"));
        assert_eq!(ev("count(distinct values(for i in 1..20000 return modulo(i, 7)))"), j("7"));
    }

    #[test]
    fn regular_expressions_share_one_budget() {
        let scope = Scope::new();
        // A million characters with a pattern that the old matcher recursed
        // on once per character.
        let long = r#"{a: "aaaaaaaaaaaaaaaa", b: a+a, c: b+b, d: c+c, e: d+d, f: e+e, g: f+f, h: g+g, i: h+h,
                       j: i+i, k: j+j, l: k+k, m: l+l, n: m+m, o: n+n, p: o+o, q: p+p}.q"#;
        assert_eq!(evaluate(&format!("matches({long}, \"^a*$\")"), &scope), Ok(j("true")));
        assert_eq!(evaluate(&format!("matches({long} , \"^(a+)+b$\")"), &scope), Ok(j("false")));
        // Many searches in one evaluation draw on the same budget.
        let many = format!("for i in 1..40 return matches({long}, \"b\")");
        let err = evaluate(&many, &scope).unwrap_err();
        assert!(err.message.contains("too expensive") || err.message.contains("too much work"), "{err}");
        assert_eq!(evaluate(r#"replace("a b  c", "\s+", "_")"#, &scope), Ok(j(r#""a_b_c""#)));
        // Compiling a pattern that expands to a large program counts too.
        let compiling = r#"for i in 1..3000 return matches("a", "((a{0,20}){0,20}){0,20}")"#;
        assert!(evaluate(compiling, &scope).unwrap_err().message.contains("too expensive"));
        assert!(evaluate(r#"for i in 1..3000 return matches("a", "^a{1,20}$")"#, &scope).is_ok());
    }

    #[test]
    fn runaway_loops_are_stopped() {
        let err = evaluate("for a in 1..1000, b in 1..1000 return a * b", &Scope::new()).unwrap_err();
        assert!(err.message.contains("too much work"));
    }
}
