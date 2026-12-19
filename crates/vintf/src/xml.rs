//! Enough XML for manifests: elements, attributes, text; comments, declarations and CDATA-free input.
//! Malformed input yields what was read up to the fault, never a panic.

#[derive(Debug, Default)]
pub struct Element {
    pub name: String,
    attrs: Vec<(String, String)>,
    children: Vec<Element>,
    text: String,
}

impl Element {
    pub fn attr(&self, name: &str) -> Option<&str> {
        self.attrs.iter().find(|(k, _)| k == name).map(|(_, v)| v.as_str())
    }
    pub fn children<'a>(&'a self, name: &'a str) -> impl Iterator<Item = &'a Element> + use<'a> {
        self.children.iter().filter(move |c| c.name == name)
    }
    pub fn text(&self) -> &str {
        self.text.trim()
    }
    pub fn child_text(&self, name: &str) -> Option<&str> {
        self.children.iter().find(|c| c.name == name).map(Element::text)
    }
}

/// The document's root element.
pub fn parse(s: &str) -> Option<Element> {
    let mut stack: Vec<Element> = vec![Element::default()];
    let mut rest = s;
    while !rest.is_empty() {
        let Some(lt) = rest.find('<') else {
            stack.last_mut()?.text.push_str(&unescape(rest));
            break;
        };
        let (text, from_tag) = rest.split_at_checked(lt)?;
        stack.last_mut()?.text.push_str(&unescape(text));
        rest = from_tag;
        if let Some(r) = rest.strip_prefix("<!--") {
            rest = r.split_once("-->").map_or("", |(_, after)| after);
            continue;
        }
        if rest.starts_with("<?") || rest.starts_with("<!") {
            rest = rest.split_once('>').map_or("", |(_, after)| after);
            continue;
        }
        let (tag, after) = rest.strip_prefix('<')?.split_once('>')?;
        rest = after;
        if tag.starts_with('/') {
            let done = stack.pop()?;
            stack.last_mut()?.children.push(done);
            continue;
        }
        let (tag, empty) = match tag.strip_suffix('/') {
            Some(t) => (t, true),
            None => (tag, false),
        };
        let (name, attrs) = tag.trim().split_once(char::is_whitespace).unwrap_or((tag.trim(), ""));
        let e = Element { name: name.to_string(), attrs: attributes(attrs), ..Element::default() };
        if empty {
            stack.last_mut()?.children.push(e);
        } else {
            stack.push(e);
        }
    }
    // Unclosed elements: close them.
    while stack.len() > 1 {
        let done = stack.pop()?;
        stack.last_mut()?.children.push(done);
    }
    stack.pop()?.children.into_iter().next()
}

fn attributes(mut s: &str) -> Vec<(String, String)> {
    let mut v = vec![];
    while let Some((key, r)) = s.split_once('=') {
        let r = r.trim_start();
        let Some(q) = r.chars().next().filter(|c| *c == '"' || *c == '\'') else { break };
        let Some((value, after)) = r.strip_prefix(q).and_then(|r| r.split_once(q)) else { break };
        v.push((key.trim().to_string(), unescape(value)));
        s = after;
    }
    v
}

fn unescape(s: &str) -> String {
    if !s.contains('&') {
        return s.to_string();
    }
    s.replace("&lt;", "<").replace("&gt;", ">").replace("&quot;", "\"").replace("&apos;", "'").replace("&amp;", "&")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn elements_attributes_text() {
        let e = parse("<?xml?><!-- c --><a x='1' y=\"two\"><b>t &amp; u</b><c/><b>v</b></a>").unwrap();
        assert_eq!((e.name.as_str(), e.attr("x"), e.attr("y")), ("a", Some("1"), Some("two")));
        let b: Vec<&str> = e.children("b").map(Element::text).collect();
        assert_eq!(b, ["t & u", "v"]);
        assert_eq!(e.children("c").count(), 1);
    }

    #[test]
    fn broken_input_does_not_panic() {
        for s in ["", "<", "<a", "<a><b>", "</a>", "<a x=>", "<a x='1>", "<!-- open"] {
            let _ = parse(s);
        }
        assert_eq!(parse("<a><b>1</b>").unwrap().child_text("b"), Some("1"));
    }
}
