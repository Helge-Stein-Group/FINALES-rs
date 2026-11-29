//! Random inputs: a small generator, byte mutations, and grammars for
//! JSON, regular expressions, FEEL, JSON Schema and forms.

use finales_core::{Json, Map};

/// xorshift64*: fast, and the same sequence for the same seed everywhere.
pub struct Rng(u64);

impl Rng {
    pub fn new(seed: u64) -> Rng {
        Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1)
    }

    pub fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    pub fn below(&mut self, n: usize) -> usize {
        if n == 0 {
            0
        } else {
            (self.next() % n as u64) as usize
        }
    }

    pub fn chance(&mut self, one_in: usize) -> bool {
        self.below(one_in) == 0
    }

    pub fn pick<'a, T: ?Sized>(&mut self, items: &[&'a T]) -> &'a T {
        items[self.below(items.len())]
    }
}

/// Bytes that parsers care about.
const TOKENS: [&str; 40] = [
    "{",
    "}",
    "[",
    "]",
    "\"",
    "\\",
    ":",
    ",",
    "<",
    ">",
    "</",
    "/>",
    "&",
    ";",
    "=",
    "'",
    "(",
    ")",
    "|",
    "*",
    "+",
    "?",
    "^",
    "$",
    ".",
    "-",
    "\r\n",
    "\n",
    " ",
    "\t",
    "\0",
    "\u{feff}",
    "%",
    "#",
    "null",
    "true",
    "1e999",
    "-0",
    "\u{1F600}",
    "9223372036854775808",
];

/// A few random edits to `input`.
pub fn mutate(rng: &mut Rng, input: &[u8]) -> Vec<u8> {
    let mut out = input.to_vec();
    for _ in 0..1 + rng.below(4) {
        let at = rng.below(out.len() + 1);
        match rng.below(8) {
            0 if !out.is_empty() => {
                let at = at.min(out.len() - 1);
                out[at] ^= 1 << rng.below(8);
            }
            1 if !out.is_empty() => {
                let end = (at + 1 + rng.below(8)).min(out.len());
                out.drain(at.min(end)..end);
            }
            2 => {
                let token = TOKENS[rng.below(TOKENS.len())].as_bytes();
                out.splice(at..at, token.iter().copied());
            }
            3 if !out.is_empty() => {
                // Repeat a piece, sometimes very often: depth and length.
                let from = rng.below(out.len());
                let to = (from + 1 + rng.below(12)).min(out.len());
                let piece: Vec<u8> = out[from..to].to_vec();
                let times = if rng.chance(12) { 2000 + rng.below(20_000) } else { 1 + rng.below(6) };
                let repeated: Vec<u8> = piece.iter().copied().cycle().take(piece.len() * times).collect();
                out.splice(at..at, repeated);
            }
            4 => out.insert(at, rng.below(256) as u8),
            5 if out.len() > 1 => out.truncate(1 + rng.below(out.len() - 1)),
            6 if !out.is_empty() => {
                let other = rng.below(out.len());
                let last = out.len() - 1;
                out.swap(at.min(last), other);
            }
            _ => {
                let digits = ["0", "-1", "65535", "4294967296", "18446744073709551615", "ffffffffffffffff", "1e308"];
                out.splice(at..at, digits[rng.below(digits.len())].bytes());
            }
        }
    }
    out
}

const WORDS: [&str; 16] = [
    "a",
    "b",
    "x",
    "name",
    "type",
    "value",
    "items",
    "key",
    "id",
    "__proto__",
    "a.b",
    "",
    " ",
    "ä",
    "0",
    "constructor",
];

pub fn word(rng: &mut Rng) -> String {
    WORDS[rng.below(WORDS.len())].to_string()
}

pub fn text(rng: &mut Rng) -> String {
    match rng.below(12) {
        0 => "a".repeat(1 + rng.below(50_000)),
        1 => "ab".repeat(rng.below(3000)),
        2 => String::new(),
        3 => "2026-11-29T10:00:00Z".to_string(),
        4 => "someone@example.org".to_string(),
        _ => (0..rng.below(24)).map(|_| rng.pick(&["a", "b", "c", "1", " ", "-", "é", "\n", "@", "."])).collect(),
    }
}

pub fn json(rng: &mut Rng, depth: usize) -> Json {
    let leaf = depth == 0 || rng.chance(3);
    match rng.below(if leaf { 6 } else { 8 }) {
        0 => Json::Null,
        1 => Json::Bool(rng.chance(2)),
        2 => Json::Int(match rng.below(6) {
            0 => i64::MAX,
            1 => i64::MIN,
            2 => 0,
            _ => rng.below(2000) as i64 - 1000,
        }),
        3 => Json::Float(match rng.below(5) {
            0 => 1e308,
            1 => -0.0,
            2 => 0.1,
            _ => rng.below(100_000) as f64 / 7.0,
        }),
        4 | 5 => Json::Str(text(rng)),
        6 => Json::Arr((0..rng.below(5)).map(|_| json(rng, depth - 1)).collect()),
        _ => {
            let mut map = Map::new();
            for _ in 0..rng.below(5) {
                map.insert(word(rng), json(rng, depth - 1));
            }
            Json::Obj(map)
        }
    }
}

pub fn regex(rng: &mut Rng, depth: usize) -> String {
    let atom = |rng: &mut Rng| -> String {
        rng.pick(&[
            "a", "b", ".", "\\d", "\\w", "\\s", "[a-c]", "[^a]", "[\\d.-]", "^", "$", "\\b", "ä", "\\.", "(?:a|b)",
            "a{2}", "",
        ])
        .to_string()
    };
    let mut out = String::new();
    for _ in 0..1 + rng.below(4) {
        let mut piece = if depth > 0 && rng.chance(3) {
            let inner = regex(rng, depth - 1);
            match rng.below(5) {
                0 => format!("(?:{inner})"),
                1 => format!("(?={inner})"),
                2 => format!("(?!{inner})"),
                3 => format!("{inner}|{}", regex(rng, depth - 1)),
                _ => format!("({inner})"),
            }
        } else {
            atom(rng)
        };
        if rng.chance(2) {
            piece.push_str(rng.pick(&[
                "*",
                "+",
                "?",
                "*?",
                "+?",
                "{0,3}",
                "{2,}",
                "{1,1000}",
                "{1000}",
                "**",
                "{,}",
                "{9999999999}",
            ]));
        }
        out.push_str(&piece);
    }
    out
}

const FUNCTIONS: [&str; 26] = [
    "string length",
    "upper case",
    "lower case",
    "substring",
    "contains",
    "starts with",
    "matches",
    "replace",
    "split",
    "string join",
    "count",
    "sum",
    "min",
    "max",
    "append",
    "concatenate",
    "reverse",
    "distinct values",
    "union",
    "flatten",
    "sublist",
    "number",
    "string",
    "not",
    "get or else",
    "date and time",
];

pub fn feel(rng: &mut Rng, depth: usize) -> String {
    if depth == 0 || rng.chance(4) {
        return match rng.below(9) {
            0 => rng.below(100).to_string(),
            1 => format!("\"{}\"", rng.pick(&["a", "abc", "", "a b", "x-1"])),
            2 => rng.pick(&["x", "y", "items", "order.amount", "nothing", "s", "big"]).to_string(),
            3 => "true".to_string(),
            4 => "null".to_string(),
            5 => "9223372036854775807".to_string(),
            6 => "0.1".to_string(),
            7 => "[1, 2, 3]".to_string(),
            _ => "{a: 1}".to_string(),
        };
    }
    let sub = |rng: &mut Rng| feel(rng, depth - 1);
    match rng.below(15) {
        0 => format!(
            "{} {} {}",
            sub(rng),
            rng.pick(&["+", "-", "*", "/", "**", "=", "!=", "<", ">=", "and", "or"]),
            sub(rng)
        ),
        1 => format!("-{}", sub(rng)),
        2 => format!("({})", sub(rng)),
        3 => format!("[{}, {}]", sub(rng), sub(rng)),
        4 => format!("{{a: {}, b: a + {}}}", sub(rng), sub(rng)),
        5 => format!("if {} then {} else {}", sub(rng), sub(rng), sub(rng)),
        6 => format!("for i in {} return {}", sub(rng), sub(rng)),
        7 => format!("for i in {}..{} return i", sub(rng), sub(rng)),
        8 => format!("some i in {} satisfies {}", sub(rng), sub(rng)),
        9 => format!("{}[{}]", sub(rng), sub(rng)),
        10 => format!("{}.a", sub(rng)),
        11 => format!("{} in ({}, [1..{}])", sub(rng), sub(rng), sub(rng)),
        12 => format!("{} between {} and {}", sub(rng), sub(rng), sub(rng)),
        13 => {
            let pattern = regex(rng, 1).replace('\\', "\\\\").replace('"', "");
            format!("{}({}, \"{pattern}\", {})", rng.pick(&["matches", "replace", "split"]), sub(rng), sub(rng))
        }
        _ => {
            let name = FUNCTIONS[rng.below(FUNCTIONS.len())];
            let arguments: Vec<String> = (0..rng.below(4)).map(|_| sub(rng)).collect();
            format!("{name}({})", arguments.join(", "))
        }
    }
}

pub fn schema(rng: &mut Rng, depth: usize) -> Json {
    let mut s = Map::new();
    if rng.chance(8) {
        return Json::Bool(rng.chance(2));
    }
    if rng.chance(2) {
        s.insert(
            "type",
            Json::from(rng.pick(&["object", "array", "string", "number", "integer", "boolean", "null", "nonsense"])),
        );
    }
    let sub = |rng: &mut Rng| if depth == 0 { Json::object() } else { schema(rng, depth - 1) };
    for _ in 0..rng.below(4) {
        match rng.below(18) {
            0 => {
                let mut properties = Map::new();
                for _ in 0..rng.below(4) {
                    properties.insert(word(rng), sub(rng));
                }
                s.insert("properties", Json::Obj(properties));
            }
            1 => drop(s.insert("required", Json::Arr((0..rng.below(3)).map(|_| Json::from(word(rng))).collect()))),
            2 => drop(s.insert("items", sub(rng))),
            3 => drop(s.insert("prefixItems", Json::Arr(vec![sub(rng), sub(rng)]))),
            4 => drop(s.insert("enum", Json::Arr((0..rng.below(4)).map(|_| json(rng, 1)).collect()))),
            5 => drop(s.insert("const", json(rng, 2))),
            6 => drop(s.insert(rng.pick(&["minimum", "maximum", "exclusiveMinimum", "multipleOf"]), json(rng, 0))),
            7 => drop(
                s.insert(rng.pick(&["minLength", "maxLength", "minItems", "maxItems", "minProperties"]), json(rng, 0)),
            ),
            8 => drop(s.insert("pattern", Json::from(regex(rng, 2)))),
            9 => {
                let key = rng.pick(&["allOf", "anyOf", "oneOf"]);
                s.insert(key, Json::Arr((0..1 + rng.below(3)).map(|_| sub(rng)).collect()));
            }
            10 => drop(s.insert("not", sub(rng))),
            11 => {
                s.insert("if", sub(rng));
                s.insert(rng.pick(&["then", "else"]), sub(rng));
            }
            12 => drop(s.insert(
                "$ref",
                Json::from(rng.pick(&[
                    "#",
                    "#/$defs/a",
                    "#/$defs/b",
                    "#/properties/a",
                    "#/nowhere",
                    "http://elsewhere",
                    "#/$defs/a/items",
                ])),
            )),
            13 => {
                let mut defs = Map::new();
                defs.insert("a", sub(rng));
                defs.insert("b", sub(rng));
                s.insert("$defs", Json::Obj(defs));
            }
            14 => drop(s.insert("additionalProperties", sub(rng))),
            15 => drop(s.insert("uniqueItems", Json::Bool(true))),
            16 => drop(s.insert("format", Json::from(rng.pick(&["date-time", "date", "email", "uuid", "what"])))),
            _ => drop(s.insert("dependentRequired", json(rng, 2))),
        }
    }
    Json::Obj(s)
}

fn component(rng: &mut Rng, depth: usize) -> Json {
    let mut c = Map::new();
    let kind = rng.pick(&[
        "textfield",
        "textarea",
        "number",
        "checkbox",
        "radio",
        "select",
        "checklist",
        "taglist",
        "datetime",
        "filepicker",
        "valuelist",
        "json",
        "group",
        "dynamiclist",
        "text",
        "separator",
        "unknown",
    ]);
    c.insert("type", Json::from(kind));
    let key = match rng.below(8) {
        0 => "__proto__.x".to_string(),
        1 => "a.".repeat(rng.below(40)) + "z",
        2 => "a.b".to_string(),
        _ => word(rng),
    };
    c.insert(if matches!(kind, "group" | "dynamiclist") { "path" } else { "key" }, Json::from(key));
    c.insert("label", Json::from(word(rng)));
    if rng.chance(3) {
        let mut validate = Map::new();
        validate.insert("required", Json::Bool(rng.chance(2)));
        validate.insert("pattern", Json::from(regex(rng, 2)));
        validate.insert(rng.pick(&["min", "max", "minLength", "maxLength", "minItems", "maxItems"]), json(rng, 0));
        c.insert("validate", Json::Obj(validate));
    }
    if rng.chance(4) {
        let mut conditional = Map::new();
        conditional.insert("hide", Json::from(format!("= {}", feel(rng, 3))));
        c.insert("conditional", Json::Obj(conditional));
    }
    if rng.chance(4) {
        c.insert("schema", schema(rng, 3));
    }
    if rng.chance(4) {
        let values = (0..rng.below(4)).map(|_| {
            let mut option = Map::new();
            option.insert("label", Json::from(word(rng)));
            option.insert("value", json(rng, 1));
            Json::Obj(option)
        });
        c.insert("values", Json::Arr(values.collect()));
    }
    if depth > 0 && matches!(kind, "group" | "dynamiclist") {
        c.insert("components", Json::Arr((0..rng.below(4)).map(|_| component(rng, depth - 1)).collect()));
    }
    Json::Obj(c)
}

pub fn form(rng: &mut Rng) -> Json {
    let mut form = Map::new();
    form.insert("type", Json::from("default"));
    form.insert("components", Json::Arr((0..rng.below(6)).map(|_| component(rng, 3)).collect()));
    Json::Obj(form)
}
