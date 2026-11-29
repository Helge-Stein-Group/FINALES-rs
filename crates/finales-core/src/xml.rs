//! A small namespace-aware XML reader, sufficient for BPMN 2.0 files.
//!
//! It builds an element tree with resolved namespaces. Document type
//! declarations are rejected outright, which rules out entity-expansion and
//! external-entity attacks; only the five predefined entities and numeric
//! character references are decoded.
//!
//! Limits: elements nest at most 128 deep, an element carries at most 256
//! attributes, and at most 256 namespace declarations are in effect at any
//! point. BPMN files stay far below all three.

use std::fmt;

#[derive(Clone, Debug, PartialEq)]
pub struct XmlError {
    pub line: usize,
    pub column: usize,
    pub message: String,
}

impl fmt::Display for XmlError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "invalid XML at line {}, column {}: {}", self.line, self.column, self.message)
    }
}

impl std::error::Error for XmlError {}

#[derive(Clone, Debug, PartialEq)]
pub struct Attribute {
    pub prefix: Option<String>,
    pub local: String,
    /// Namespace URI. Unprefixed attributes have none, per the XML
    /// namespaces specification.
    pub namespace: Option<String>,
    pub value: String,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Node {
    Element(Element),
    Text(String),
}

#[derive(Clone, Debug, PartialEq)]
pub struct Element {
    pub prefix: Option<String>,
    pub local: String,
    pub namespace: Option<String>,
    pub attributes: Vec<Attribute>,
    pub children: Vec<Node>,
}

impl Element {
    /// The value of the unprefixed attribute `name`.
    pub fn attr(&self, name: &str) -> Option<&str> {
        self.attributes.iter().find(|a| a.prefix.is_none() && a.local == name).map(|a| a.value.as_str())
    }

    /// The value of the attribute `name` in `namespace`.
    pub fn attr_ns(&self, namespace: &str, name: &str) -> Option<&str> {
        self.attributes
            .iter()
            .find(|a| a.namespace.as_deref() == Some(namespace) && a.local == name)
            .map(|a| a.value.as_str())
    }

    pub fn is(&self, namespace: &str, local: &str) -> bool {
        self.local == local && self.namespace.as_deref() == Some(namespace)
    }

    pub fn elements(&self) -> impl Iterator<Item = &Element> {
        self.children.iter().filter_map(|n| match n {
            Node::Element(e) => Some(e),
            Node::Text(_) => None,
        })
    }

    pub fn children_named<'a>(&'a self, namespace: &'a str, local: &'a str) -> impl Iterator<Item = &'a Element> {
        self.elements().filter(move |e| e.is(namespace, local))
    }

    pub fn child(&self, namespace: &str, local: &str) -> Option<&Element> {
        self.elements().find(|e| e.is(namespace, local))
    }

    /// The concatenated text content of this element, trimmed.
    pub fn text(&self) -> String {
        let mut out = String::new();
        for child in &self.children {
            if let Node::Text(t) = child {
                out.push_str(t);
            }
        }
        out.trim().to_string()
    }
}

/// Parses a document and returns its root element.
pub fn parse(text: &str) -> Result<Element, XmlError> {
    let src = text.strip_prefix('\u{feff}').unwrap_or(text);
    let mut p = Parser { src: src.as_bytes(), text: src, pos: 0, depth: 0, scopes: Vec::new() };
    p.prolog()?;
    if p.peek() != Some(b'<') {
        return Err(p.err("expected the root element"));
    }
    let root = p.element()?;
    p.misc()?;
    if p.pos != p.src.len() {
        return Err(p.err("unexpected content after the root element"));
    }
    Ok(root)
}

/// Escapes text for use in element content or a double-quoted attribute.
pub fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\n' => out.push_str("&#10;"),
            c => out.push(c),
        }
    }
    out
}

const MAX_DEPTH: usize = 128;
/// Attributes on one element.
const MAX_ATTRIBUTES: usize = 256;
/// Namespace declarations in effect at one point of the document. Every
/// prefixed name is looked up among them, so the list must stay short.
const MAX_SCOPES: usize = 256;
const XML_NS: &str = "http://www.w3.org/XML/1998/namespace";

struct Parser<'a> {
    src: &'a [u8],
    text: &'a str,
    pos: usize,
    depth: usize,
    /// Namespace declarations in effect; each entry is (prefix, uri) and the
    /// innermost declaration is last.
    scopes: Vec<(String, String)>,
}

fn is_name_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.' | b':') || b >= 0x80
}

impl<'a> Parser<'a> {
    fn err(&self, message: &str) -> XmlError {
        let upto = &self.src[..self.pos.min(self.src.len())];
        let line = upto.iter().filter(|b| **b == b'\n').count() + 1;
        let column = upto.iter().rev().take_while(|b| **b != b'\n').count() + 1;
        XmlError { line, column, message: message.to_string() }
    }

    fn peek(&self) -> Option<u8> {
        self.src.get(self.pos).copied()
    }

    fn starts_with(&self, s: &str) -> bool {
        self.src[self.pos..].starts_with(s.as_bytes())
    }

    fn skip_ws(&mut self) {
        while matches!(self.peek(), Some(b' ' | b'\t' | b'\n' | b'\r')) {
            self.pos += 1;
        }
    }

    /// Advances past `terminator`, returning the text before it.
    fn until(&mut self, terminator: &str, what: &str) -> Result<&'a str, XmlError> {
        match self.text[self.pos..].find(terminator) {
            Some(offset) => {
                let found = &self.text[self.pos..self.pos + offset];
                self.pos += offset + terminator.len();
                Ok(found)
            }
            None => Err(self.err(&format!("unterminated {what}"))),
        }
    }

    fn prolog(&mut self) -> Result<(), XmlError> {
        self.skip_ws();
        if self.starts_with("<?xml") {
            self.until("?>", "XML declaration")?;
        }
        self.misc()
    }

    /// Skips whitespace, comments and processing instructions.
    fn misc(&mut self) -> Result<(), XmlError> {
        loop {
            self.skip_ws();
            if self.starts_with("<!--") {
                self.pos += 4;
                self.until("-->", "comment")?;
            } else if self.starts_with("<?") {
                self.until("?>", "processing instruction")?;
            } else if self.starts_with("<!DOCTYPE") || self.starts_with("<!doctype") {
                return Err(self.err("document type declarations are not accepted"));
            } else {
                return Ok(());
            }
        }
    }

    fn name(&mut self) -> Result<&'a str, XmlError> {
        let start = self.pos;
        while self.peek().is_some_and(is_name_byte) {
            self.pos += 1;
        }
        if start == self.pos {
            return Err(self.err("expected a name"));
        }
        Ok(&self.text[start..self.pos])
    }

    fn decode(&self, raw: &str) -> Result<String, XmlError> {
        if !raw.contains('&') {
            return Ok(raw.to_string());
        }
        let mut out = String::with_capacity(raw.len());
        let mut rest = raw;
        while let Some(amp) = rest.find('&') {
            out.push_str(&rest[..amp]);
            let after = &rest[amp + 1..];
            let semi = after.find(';').ok_or_else(|| self.err("unterminated entity reference"))?;
            let entity = &after[..semi];
            match entity {
                "lt" => out.push('<'),
                "gt" => out.push('>'),
                "amp" => out.push('&'),
                "quot" => out.push('"'),
                "apos" => out.push('\''),
                _ => {
                    let code = if let Some(hex) = entity.strip_prefix("#x").or_else(|| entity.strip_prefix("#X")) {
                        u32::from_str_radix(hex, 16).ok()
                    } else if let Some(dec) = entity.strip_prefix('#') {
                        dec.parse::<u32>().ok()
                    } else {
                        return Err(self.err(&format!("unknown entity &{entity};")));
                    };
                    out.push(code.and_then(char::from_u32).ok_or_else(|| self.err("invalid character reference"))?);
                }
            }
            rest = &after[semi + 1..];
        }
        out.push_str(rest);
        Ok(out)
    }

    fn resolve(&self, prefix: &str) -> Option<String> {
        if prefix == "xml" {
            return Some(XML_NS.to_string());
        }
        self.scopes.iter().rev().find(|(p, _)| p == prefix).map(|(_, uri)| uri.clone()).filter(|u| !u.is_empty())
    }

    fn element(&mut self) -> Result<Element, XmlError> {
        self.depth += 1;
        if self.depth > MAX_DEPTH {
            return Err(self.err("document is nested too deeply"));
        }
        self.pos += 1; // '<'
        let qname = self.name()?;
        let scope_mark = self.scopes.len();

        let mut raw_attrs: Vec<(&'a str, String)> = Vec::new();
        let mut seen: std::collections::HashSet<&'a str> = std::collections::HashSet::new();
        let self_closing = loop {
            let before = self.pos;
            self.skip_ws();
            match self.peek() {
                Some(b'>') => {
                    self.pos += 1;
                    break false;
                }
                Some(b'/') if self.starts_with("/>") => {
                    self.pos += 2;
                    break true;
                }
                Some(_) => {
                    if before == self.pos {
                        return Err(self.err("expected whitespace before the attribute"));
                    }
                    let name = self.name()?;
                    self.skip_ws();
                    if self.peek() != Some(b'=') {
                        return Err(self.err("expected '=' after the attribute name"));
                    }
                    self.pos += 1;
                    self.skip_ws();
                    let quote = match self.peek() {
                        Some(q @ (b'"' | b'\'')) => q,
                        _ => return Err(self.err("expected a quoted attribute value")),
                    };
                    self.pos += 1;
                    let raw = self.until(if quote == b'"' { "\"" } else { "'" }, "attribute value")?;
                    if raw.contains('<') {
                        return Err(self.err("'<' is not allowed in an attribute value"));
                    }
                    if raw_attrs.len() >= MAX_ATTRIBUTES {
                        return Err(self.err(&format!("an element has more than {MAX_ATTRIBUTES} attributes")));
                    }
                    // A short list is scanned; a long one is looked up.
                    let duplicate = if raw_attrs.len() < 16 {
                        raw_attrs.iter().any(|(n, _)| *n == name)
                    } else {
                        if seen.is_empty() {
                            seen.extend(raw_attrs.iter().map(|(n, _)| *n));
                        }
                        !seen.insert(name)
                    };
                    if duplicate {
                        return Err(self.err(&format!("duplicate attribute {name}")));
                    }
                    let value = self.decode(raw)?;
                    let declared = match name.strip_prefix("xmlns") {
                        Some("") => Some(""),
                        Some(rest) => rest.strip_prefix(':'),
                        None => None,
                    };
                    if let Some(prefix) = declared {
                        if self.scopes.len() >= MAX_SCOPES {
                            return Err(self.err("too many namespace declarations are in effect"));
                        }
                        self.scopes.push((prefix.to_string(), value.clone()));
                    }
                    raw_attrs.push((name, value));
                }
                None => return Err(self.err("unterminated start tag")),
            }
        };

        let (prefix, local) = split_qname(qname);
        let namespace = match &prefix {
            Some(p) => Some(self.resolve(p).ok_or_else(|| self.err(&format!("undeclared namespace prefix {p}")))?),
            None => self.resolve(""),
        };
        let mut attributes = Vec::with_capacity(raw_attrs.len());
        for (name, value) in raw_attrs {
            let (attr_prefix, attr_local) = split_qname(name);
            let attr_ns = match &attr_prefix {
                Some(p) if p == "xmlns" => None,
                Some(p) => Some(self.resolve(p).ok_or_else(|| self.err(&format!("undeclared namespace prefix {p}")))?),
                None => None,
            };
            attributes.push(Attribute { prefix: attr_prefix, local: attr_local, namespace: attr_ns, value });
        }

        let mut children = Vec::new();
        if !self_closing {
            loop {
                if self.starts_with("</") {
                    self.pos += 2;
                    let closing = self.name()?;
                    if closing != qname {
                        return Err(self.err(&format!("expected </{qname}>, found </{closing}>")));
                    }
                    self.skip_ws();
                    if self.peek() != Some(b'>') {
                        return Err(self.err("expected '>'"));
                    }
                    self.pos += 1;
                    break;
                } else if self.starts_with("<!--") {
                    self.pos += 4;
                    self.until("-->", "comment")?;
                } else if self.starts_with("<![CDATA[") {
                    self.pos += 9;
                    let data = self.until("]]>", "CDATA section")?;
                    push_text(&mut children, data.to_string());
                } else if self.starts_with("<?") {
                    self.until("?>", "processing instruction")?;
                } else if self.starts_with("<!") {
                    return Err(self.err("document type declarations are not accepted"));
                } else if self.peek() == Some(b'<') {
                    children.push(Node::Element(self.element()?));
                } else if self.peek().is_none() {
                    return Err(self.err(&format!("missing </{qname}>")));
                } else {
                    let start = self.pos;
                    while self.peek().is_some_and(|b| b != b'<') {
                        self.pos += 1;
                    }
                    let decoded = self.decode(&self.text[start..self.pos])?;
                    push_text(&mut children, decoded);
                }
            }
        }

        self.scopes.truncate(scope_mark);
        self.depth -= 1;
        Ok(Element { prefix, local, namespace, attributes, children })
    }
}

fn split_qname(qname: &str) -> (Option<String>, String) {
    match qname.split_once(':') {
        Some((prefix, local)) => (Some(prefix.to_string()), local.to_string()),
        None => (None, qname.to_string()),
    }
}

fn push_text(children: &mut Vec<Node>, text: String) {
    if let Some(Node::Text(last)) = children.last_mut() {
        last.push_str(&text);
    } else {
        children.push(Node::Text(text));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const BPMN: &str = "http://www.omg.org/spec/BPMN/20100524/MODEL";
    const ZEEBE: &str = "http://camunda.org/schema/zeebe/1.0";

    #[test]
    fn parses_namespaced_bpmn() {
        let doc = r#"<?xml version="1.0" encoding="UTF-8"?>
            <!-- exported -->
            <bpmn:definitions xmlns:bpmn="http://www.omg.org/spec/BPMN/20100524/MODEL"
                              xmlns:zeebe="http://camunda.org/schema/zeebe/1.0" id="D1">
              <bpmn:process id="p" isExecutable="true">
                <bpmn:userTask id="t" name="Review &amp; sign">
                  <bpmn:extensionElements>
                    <zeebe:formDefinition formId='review'/>
                  </bpmn:extensionElements>
                </bpmn:userTask>
                <bpmn:sequenceFlow id="f"><bpmn:conditionExpression>= a &lt; 5</bpmn:conditionExpression></bpmn:sequenceFlow>
                <bpmn:scriptTask id="s"><bpmn:script><![CDATA[a < b && c]]></bpmn:script></bpmn:scriptTask>
              </bpmn:process>
            </bpmn:definitions>"#;
        let root = parse(doc).unwrap();
        assert!(root.is(BPMN, "definitions"));
        assert_eq!(root.attr("id"), Some("D1"));
        let process = root.child(BPMN, "process").unwrap();
        let task = process.child(BPMN, "userTask").unwrap();
        assert_eq!(task.attr("name"), Some("Review & sign"));
        let form = task.child(BPMN, "extensionElements").unwrap().child(ZEEBE, "formDefinition").unwrap();
        assert_eq!(form.attr("formId"), Some("review"));
        let flow = process.child(BPMN, "sequenceFlow").unwrap();
        assert_eq!(flow.child(BPMN, "conditionExpression").unwrap().text(), "= a < 5");
        assert_eq!(process.child(BPMN, "scriptTask").unwrap().child(BPMN, "script").unwrap().text(), "a < b && c");
    }

    #[test]
    fn default_namespace_and_prefix_free_models() {
        let doc = r#"<definitions xmlns="http://www.omg.org/spec/BPMN/20100524/MODEL"
                                  xmlns:xsi="http://www.w3.org/2001/XMLSchema-instance">
                       <process id="p"><task id="t" xsi:type="tTask"/></process></definitions>"#;
        let root = parse(doc).unwrap();
        let task = root.child(BPMN, "process").unwrap().child(BPMN, "task").unwrap();
        assert_eq!(task.attr_ns("http://www.w3.org/2001/XMLSchema-instance", "type"), Some("tTask"));
        assert_eq!(task.attr("type"), None);
    }

    #[test]
    fn rejects_malformed_and_hostile_documents() {
        for bad in [
            "",
            "<a>",
            "<a></b>",
            "<a b=1/>",
            "<a b='1' b='2'/>",
            "<x:a/>",
            "<a>&bogus;</a>",
            "<a/><b/>",
            "<!DOCTYPE a [<!ENTITY x 'y'>]><a>&x;</a>",
            "<a><!DOCTYPE b></a>",
        ] {
            assert!(parse(bad).is_err(), "should reject {bad:?}");
        }
        let deep = "<a>".repeat(200) + &"</a>".repeat(200);
        assert!(parse(&deep).is_err());
    }

    #[test]
    fn attributes_and_namespace_declarations_are_capped() {
        let with = |count: usize, name: &str| {
            let mut doc = String::from("<a");
            for i in 0..count {
                doc.push_str(&format!(" {name}{i}=\"v\""));
            }
            doc + "/>"
        };
        assert_eq!(parse(&with(256, "k")).unwrap().attributes.len(), 256);
        assert!(parse(&with(257, "k")).unwrap_err().message.contains("more than 256 attributes"));
        // 50,000 attributes are refused at once instead of being compared
        // pairwise.
        assert!(parse(&with(50_000, "k")).is_err());
        // Duplicates are found in long lists as in short ones.
        let twice = with(200, "k").replace("/>", " k150='again'/>");
        assert!(parse(&twice).unwrap_err().message.contains("duplicate attribute k150"));
        // Declarations pile up along the nesting; the total is bounded.
        let level = with(100, "xmlns:p").replace("<a", "<e").replace("/>", ">");
        let nested = level.repeat(3) + &"</e>".repeat(3);
        assert!(parse(&nested).unwrap_err().message.contains("namespace declarations"));
        assert!(parse(&(level.repeat(2) + &"</e>".repeat(2))).is_ok());
    }

    #[test]
    fn character_references_and_escape() {
        let root = parse("<a t=\"&#65;&#x42;\">x&#10;y</a>").unwrap();
        assert_eq!(root.attr("t"), Some("AB"));
        assert_eq!(root.text(), "x\ny");
        assert_eq!(escape("a<b & \"c\""), "a&lt;b &amp; &quot;c&quot;");
    }
}
