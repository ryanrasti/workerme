//! The XML of S3's requests and answers. Each is read into these structs, and what seal sends is written from
//! them. So it has only these elements, where they belong, and any reader of it, however simple, finds what
//! seal meant, and nothing that the store or a client hid in a comment, say.

use bytes::Bytes;
use serde::{Deserialize, Serialize};

/// By the name of its root.
#[derive(Debug, Serialize, Deserialize)]
pub enum Document {
    ListBucketResult(Objects),
    InitiateMultipartUploadResult(Upload),
    ListPartsResult(Parts),
    CompleteMultipartUpload(Complete),
    CompleteMultipartUploadResult(Completed),
    Error(Failure),
}

#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
pub struct Objects {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub prefix: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub delimiter: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub start_after: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub continuation_token: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_continuation_token: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub key_count: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_keys: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub encoding_type: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub is_truncated: Option<bool>,
    pub contents: Vec<Object>,
    pub common_prefixes: Vec<CommonPrefix>,
}

#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct Object {
    pub key: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_modified: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub e_tag: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub size: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub storage_class: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub owner: Option<Owner>,
}

#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct CommonPrefix {
    pub prefix: String,
}

#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
pub struct Owner {
    #[serde(rename = "ID")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
}

#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct Upload {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bucket: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    /// As the store or seal has it.
    pub upload_id: String,
}

#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
pub struct Parts {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bucket: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub upload_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub owner: Option<Owner>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub storage_class: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub part_number_marker: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    /// Stores may leave it empty on the last page.
    pub next_part_number_marker: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_parts: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub is_truncated: Option<bool>,
    #[serde(rename = "Part")]
    pub parts: Vec<Part>,
}

#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct Part {
    pub part_number: u16,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_modified: Option<String>,
    pub e_tag: String,
    /// Only in lists.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub size: Option<u64>,
}

#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
pub struct Complete {
    #[serde(rename = "Part")]
    pub parts: Vec<Part>,
}

#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
pub struct Completed {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub location: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bucket: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub e_tag: Option<String>,
}

#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct Failure {
    pub code: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

impl Document {
    /// An error if it's cut short, or of no kind above: a store can begin to answer 200 and then fail.
    pub fn read(xml: &[u8]) -> Result<Self, String> {
        let xml = str::from_utf8(xml).map_err(|e| e.to_string())?;
        quick_xml::de::from_str(xml).map_err(|e| e.to_string())
    }

    pub fn write(&self) -> Bytes {
        let mut xml =
            quick_xml::se::to_string(self).expect("they all have elements and text alone");
        // As in S3: some clients look for it.
        if !matches!(self, Self::Error(_)) {
            let name_end = xml.find(['>', '/']).expect("it has a root");
            xml.insert_str(name_end, " xmlns=\"http://s3.amazonaws.com/doc/2006-03-01/\"");
        }
        format!("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n{xml}").into()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rewritten(xml: &str) -> Result<String, String> {
        let xml = Document::read(xml.as_bytes())?.write();
        let xml = str::from_utf8(&xml).unwrap();
        let xml = xml.strip_prefix("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n").unwrap();
        Ok(xml.replacen(" xmlns=\"http://s3.amazonaws.com/doc/2006-03-01/\"", "", 1))
    }

    #[test]
    fn writes_only_what_it_knows() {
        let xml = "\u{feff}<?xml version=\"1.0\"?><!DOCTYPE x><!--<ListPartsResult>-->\n\
            <ListPartsResult xmlns=\"x\" a='>'><!--<UploadId>1</UploadId>--><Key> &lt;UploadId>é </Key >\
            <?a <UploadId>2</UploadId>?><Other><UploadId>4</UploadId></Other>\
            <ChecksumType>6</ChecksumType><Size>7</Size><UploadId b=\"<UploadId>8\">9</UploadId>\
            <Part> <PartNumber>1</PartNumber><ETag><![CDATA[<UploadId>]]></ETag><Size> 1 </Size>\
            <ChecksumSHA1/><UploadId>10</UploadId></Part><Owner/></ListPartsResult>";
        let want = "<ListPartsResult><Key> &lt;UploadId&gt;é </Key><UploadId>9</UploadId><Owner/>\
            <Part><PartNumber>1</PartNumber><ETag>&lt;UploadId&gt;</ETag><Size>1</Size></Part>\
            </ListPartsResult>";
        assert_eq!(rewritten(xml).unwrap(), want);
        assert_eq!(rewritten(want).unwrap(), want);
    }

    #[test]
    fn has_the_namespace() {
        let empty = Document::read(b"<ListPartsResult/>").unwrap().write();
        let root = b"<ListPartsResult xmlns=\"http://s3.amazonaws.com/doc/2006-03-01/\"/>";
        assert!(empty.ends_with(root), "{empty:?}");
    }

    #[test]
    fn refuses_what_is_not_whole_or_clear() {
        for xml in [
            "",
            " ",
            "text",
            "<Other/>",
            "<Error",
            "<Error>",
            "<Error/>",
            "<Error><Code>a</Code>",
            "<Error><Code>a</Code></Error",
            "<Error><Code>a</Code><Code>b</Code></Error>",
            "<Error><Code><Code>a</Code></Code></Error>",
            "<Error><Code>&unknown;</Code></Error>",
        ] {
            assert!(Document::read(xml.as_bytes()).is_err(), "{xml}");
        }
        assert!(Document::read(b"<Error><Code>\xff</Code></Error>").is_err());
        assert_eq!(
            rewritten("<Error><Code>a</Code></Error>").unwrap(),
            "<Error><Code>a</Code></Error>"
        );
    }

    #[test]
    fn lists_keep_odd_names() {
        let xml = "<ListBucketResult><Contents><Key> a\n&#13;&amp;lt; </Key><Size>1</Size></Contents>\
            <CommonPrefixes><Prefix> </Prefix></CommonPrefixes></ListBucketResult>";
        assert_eq!(rewritten(xml).unwrap(), xml);
    }
}
