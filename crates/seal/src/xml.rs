//! The XML of S3's answers and requests, read by `quick-xml`. Only what must change does.

use std::borrow::Cow;
use std::ops::Range;

use quick_xml::Reader;
use quick_xml::escape::{escape, unescape};
use quick_xml::events::Event;

use crate::error::{Error, unavailable};

type Result<T> = std::result::Result<T, String>;

struct Element<'a> {
    name: &'a str,
    parent: Option<usize>,
    /// With its tags.
    whole: Range<usize>,
    content: Range<usize>,
}

/// The document's elements, in order. An error if it isn't whole, or its root isn't `root`: a store can
/// begin to answer 200 and then fail.
fn elements<'a>(xml: &'a str, root: &str) -> Result<Vec<Element<'a>>> {
    let mut reader = Reader::from_str(xml);
    let mut elements = Vec::<Element>::new();
    let mut open = Vec::new();
    loop {
        let start = reader.buffer_position() as usize;
        let event = reader.read_event().map_err(|e| e.to_string())?;
        let end = reader.buffer_position() as usize;
        let (length, is_open) = match &event {
            Event::Start(tag) => (tag.name().0.len(), true),
            Event::Empty(tag) => (tag.name().0.len(), false),
            Event::End(_) => {
                let ended: usize = open.pop().ok_or("an end without a start")?;
                elements[ended].whole.end = end;
                elements[ended].content.end = start;
                continue;
            }
            Event::Eof => break,
            _ => continue,
        };
        let name = &xml[start + 1..][..length];
        let parent = open.last().copied();
        if parent.is_none() && (!elements.is_empty() || name != root) {
            return Err(format!("{name} instead of one {root}"));
        }
        if is_open {
            open.push(elements.len());
        }
        elements.push(Element { name, parent, whole: start..end, content: end..end });
    }
    if elements.is_empty() || !open.is_empty() {
        return Err(format!("no whole {root}"));
    }
    Ok(elements)
}

fn text<'a>(xml: &'a str, element: &Element) -> Result<Cow<'a, str>> {
    let text = &xml[element.content.clone()];
    if text.contains('<') {
        return Err(format!("{} has more than text", element.name));
    }
    unescape(text).map_err(|e| e.to_string())
}

/// A store's answer with the text of the elements `names` changed, and without checksums, which are of the
/// ciphertext. `with` gets each element's name and text.
pub fn change(
    xml: &str,
    root: &str,
    names: &[&str],
    mut with: impl FnMut(&str, &str) -> std::result::Result<String, Error>,
) -> std::result::Result<String, Error> {
    let mut changed = String::with_capacity(xml.len());
    let mut copied = 0;
    for element in elements(xml, root).map_err(unavailable)? {
        let (replaced, new) = if element.name.starts_with("Checksum") {
            (element.whole, String::new())
        } else if names.contains(&element.name) {
            let new = with(element.name, &text(xml, &element).map_err(unavailable)?)?;
            (element.content, new)
        } else {
            continue;
        };
        // Else it's in one that's gone.
        if replaced.start >= copied {
            changed += &xml[copied..replaced.start];
            changed += &escape(&new);
            copied = replaced.end;
        }
    }
    Ok(changed + &xml[copied..])
}

/// A part, in an upload's list or in the request to complete one.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Part {
    pub number: u16,
    /// Without quotes, which are optional.
    pub etag: String,
    /// As stored. Only in lists.
    pub size: Option<u64>,
}

#[derive(Debug, Default)]
pub struct Parts {
    pub parts: Vec<Part>,
    /// Whether there are more, after number `next`.
    pub is_truncated: bool,
    pub next: u16,
}

pub fn parts(xml: &str, root: &str) -> Result<Parts> {
    let elements = elements(xml, root)?;
    let mut list = Parts::default();
    for (i, element) in elements.iter().enumerate().filter(|(_, e)| e.parent == Some(0)) {
        match element.name {
            "IsTruncated" => list.is_truncated = text(xml, element)?.trim() == "true",
            "NextPartNumberMarker" => list.next = text(xml, element)?.trim().parse().unwrap_or(0),
            _ => {}
        }
        if element.name != "Part" {
            continue;
        }
        let children = || elements[i + 1..].iter().take_while(|e| e.parent != Some(0));
        let child = |name: &str| {
            let mut found = children().filter(|e| e.parent == Some(i) && e.name == name);
            let child = found.next().map(|e| text(xml, e)).transpose()?;
            if found.next().is_some() { Err(format!("{name} is repeated")) } else { Ok(child) }
        };
        let number = child("PartNumber")?.and_then(|n| n.trim().parse().ok());
        let etag = child("ETag")?.ok_or("a part without an ETag")?;
        list.parts.push(Part {
            number: number.ok_or("a part without a number")?,
            etag: etag.trim().trim_matches('"').to_owned(),
            size: child("Size")?.and_then(|n| n.trim().parse().ok()),
        });
    }
    Ok(list)
}

/// The request to complete an upload.
pub fn complete(parts: &[Part]) -> String {
    let mut xml = String::from("<CompleteMultipartUpload>");
    for Part { number, etag, .. } in parts {
        let etag = escape(format!("\"{etag}\"")).into_owned();
        xml += &format!("<Part><PartNumber>{number}</PartNumber><ETag>{etag}</ETag></Part>");
    }
    xml + "</CompleteMultipartUpload>"
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn changes_only_what_it_must() {
        let xml = "<?xml version=\"1.0\"?>\n<L xmlns=\"x\"><Key>&lt;Size>9</Key ><Size>1</Size>\
                   <ChecksumA><Size>7</Size></ChecksumA><C a='>'> <Size a=\"b\">20</Size></C>\
                   <ChecksumB/><Sizes>3</Sizes><!-- <Size>4</Size> --></L>\n";
        let want = "<?xml version=\"1.0\"?>\n<L xmlns=\"x\"><Key>&lt;Size>9</Key ><Size>&lt;1</Size>\
                    <C a='>'> <Size a=\"b\">&lt;20</Size></C>\
                    <Sizes>3</Sizes><!-- <Size>4</Size> --></L>\n";
        let less = |_: &str, n: &str| Ok(format!("<{n}"));
        assert_eq!(change(xml, "L", &["Size"], less).unwrap(), want);
        assert!(change(xml, "L", &["Size"], |_, _| Err(unavailable("no"))).is_err());
        assert!(change(xml, "L", &["C"], less).is_err());
    }

    #[test]
    fn refuses_what_is_not_whole() {
        for xml in ["", " ", "text", "<L>", "<L", "<L><a></L>", "<Error/>", "<L/><L/>", "</L>"] {
            assert!(elements(xml, "L").is_err(), "{xml}");
        }
        assert!(elements("<L/>", "L").is_ok());
    }

    #[test]
    fn reads_parts() {
        let part = "<PartNumber> 1 </PartNumber><ETag>&quot;a&amp;b&quot;</ETag>";
        let list = format!(
            "<L><IsTruncated>true</IsTruncated><NextPartNumberMarker>5</NextPartNumberMarker>\
             <Part>{part}<Size>7</Size></Part><O><IsTruncated>false</IsTruncated></O></L>"
        );
        let found = parts(&list, "L").unwrap();
        assert_eq!(found.parts, [Part { number: 1, etag: "a&b".into(), size: Some(7) }]);
        assert!(found.is_truncated);
        assert_eq!(found.next, 5);
        let again = parts(&complete(&found.parts), "CompleteMultipartUpload").unwrap();
        assert_eq!(again.parts, [Part { number: 1, etag: "a&b".into(), size: None }]);
        assert!(!again.is_truncated);

        for part in [
            "",
            "<PartNumber>1</PartNumber>",
            "<ETag>a</ETag>",
            "<PartNumber>x</PartNumber><ETag>a</ETag>",
            "<PartNumber>70000</PartNumber><ETag>a</ETag>",
            "<PartNumber>1</PartNumber><PartNumber>2</PartNumber><ETag>a</ETag>",
            "<PartNumber>1</PartNumber><ETag><![CDATA[a]]></ETag>",
            "<PartNumber>1</PartNumber><ETag>&unknown;</ETag>",
        ] {
            assert!(parts(&format!("<L><Part>{part}</Part></L>"), "L").is_err(), "{part}");
        }
    }
}
