use anyhow::{Result, bail};

pub(super) struct XmlTagSpan {
    end: usize,
    pub(super) attr_start: usize,
    pub(super) attr_end: usize,
    self_closing: bool,
}

pub(super) struct XmlAttr {
    pub(super) name: String,
    value: String,
    pub(super) val_start: usize,
    pub(super) val_end: usize,
}

pub(super) fn strip_xml_comments(xml: &str) -> Result<String> {
    let mut out = String::with_capacity(xml.len());
    let mut rest = xml;
    while let Some(start) = rest.find("<!--") {
        let before = &rest[..start];
        if before.contains("-->") {
            bail!("malformed XML: unexpected comment terminator `-->`");
        }
        out.push_str(before);
        let after_open = &rest[start + 4..];
        let Some(end) = after_open.find("-->") else {
            bail!("malformed XML: unclosed comment `<!--`");
        };
        rest = &after_open[end + 3..];
    }
    if rest.contains("-->") {
        bail!("malformed XML: unexpected comment terminator `-->`");
    }
    out.push_str(rest);
    Ok(out)
}

pub(super) fn validate_xml_structure(clean_xml: &str) -> Result<()> {
    let mut in_tag = false;
    let mut quote: Option<u8> = None;

    for byte in clean_xml.bytes() {
        match (in_tag, quote, byte) {
            (false, _, b'<') => in_tag = true,
            (false, _, b'>') => bail!("malformed XML: unexpected `>` outside tag"),
            (true, None, b'"' | b'\'') => quote = Some(byte),
            (true, Some(q), b) if b == q => quote = None,
            (true, None, b'<') => bail!("malformed XML: unclosed tag before `<`"),
            (true, None, b'>') => in_tag = false,
            _ => {}
        }
    }

    if in_tag || quote.is_some() {
        bail!("malformed XML: truncated tag or unterminated attribute quote");
    }

    let assembly_opens = find_opening_tags(clean_xml, "assembly")?;
    if assembly_opens.is_empty() || !clean_xml.contains("</assembly>") {
        bail!("malformed XML: missing balanced <assembly>...</assembly> root element");
    }

    Ok(())
}

pub(super) fn find_opening_tags(xml: &str, tag_name: &str) -> Result<Vec<XmlTagSpan>> {
    let bytes = xml.as_bytes();
    let mut spans = Vec::new();
    let mut pos = 0;

    while pos < bytes.len() {
        if bytes[pos] != b'<' {
            pos += 1;
            continue;
        }
        // ASCII `<` (0x3C) is always a UTF-8 character boundary.
        if xml[pos..].starts_with("<!--") {
            let Some(end_rel) = xml[pos + 4..].find("-->") else {
                bail!("malformed XML: unclosed comment `<!--`");
            };
            pos = pos + 4 + end_rel + 3;
            continue;
        }

        let tag_end = find_tag_close(bytes, pos + 1)?;
        let inner = &xml[pos + 1..tag_end];
        let trimmed = inner.trim_start();

        if !trimmed.starts_with('/') && !trimmed.starts_with('?') && !trimmed.starts_with('!') {
            let name_len = trimmed
                .find(|c: char| c.is_ascii_whitespace() || c == '/')
                .unwrap_or(trimmed.len());
            if &trimmed[..name_len] == tag_name {
                let lead_ws = inner.len() - trimmed.len();
                let attr_start = pos + 1 + lead_ws + name_len;
                let trimmed_end = inner.trim_end();
                let self_closing = trimmed_end.ends_with('/');
                let attr_end = if self_closing {
                    pos + 1 + trimmed_end.len() - 1
                } else {
                    tag_end
                };
                spans.push(XmlTagSpan {
                    end: tag_end + 1,
                    attr_start,
                    attr_end,
                    self_closing,
                });
            }
        }

        pos = tag_end + 1;
    }

    Ok(spans)
}

fn find_tag_close(bytes: &[u8], mut pos: usize) -> Result<usize> {
    let mut quote: Option<u8> = None;
    while pos < bytes.len() {
        match (quote, bytes[pos]) {
            (None, b'"' | b'\'') => quote = Some(bytes[pos]),
            (Some(q), b) if b == q => quote = None,
            (None, b'<') => bail!("malformed XML: unexpected `<` inside tag"),
            (None, b'>') => return Ok(pos),
            _ => {}
        }
        pos += 1;
    }
    bail!("malformed XML: unclosed tag `<`")
}

pub(super) fn parse_xml_attributes(raw: &str) -> Result<Vec<XmlAttr>> {
    let bytes = raw.as_bytes();
    let mut attrs = Vec::new();
    let mut i = 0;

    while i < bytes.len() {
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }

        let name_start = i;
        while i < bytes.len() && !bytes[i].is_ascii_whitespace() && bytes[i] != b'=' {
            i += 1;
        }
        let name = &raw[name_start..i];
        if name.is_empty() {
            bail!("malformed XML attribute in `{raw}`");
        }

        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() || bytes[i] != b'=' {
            bail!("malformed XML: missing `=` after attribute `{name}`");
        }
        i += 1;

        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() || (bytes[i] != b'"' && bytes[i] != b'\'') {
            bail!("malformed XML: missing opening quote for attribute `{name}`");
        }
        let quote = bytes[i];
        i += 1;
        let val_start = i;
        while i < bytes.len() && bytes[i] != quote {
            i += 1;
        }
        if i >= bytes.len() {
            bail!("malformed XML: unterminated quote for attribute `{name}`");
        }
        let val_end = i;
        i += 1;

        attrs.push(XmlAttr {
            name: name.to_owned(),
            value: raw[val_start..val_end].to_owned(),
            val_start,
            val_end,
        });
    }

    Ok(attrs)
}

pub(super) fn attr_value<'a>(attrs: &'a [XmlAttr], name: &str) -> Option<&'a str> {
    attrs
        .iter()
        .find(|attr| attr.name == name)
        .map(|attr| attr.value.as_str())
}

pub(super) fn collect_assembly_identities(clean_xml: &str) -> Result<Vec<Vec<XmlAttr>>> {
    let tags = find_opening_tags(clean_xml, "assemblyIdentity")?;
    let mut results = Vec::with_capacity(tags.len());
    for tag in tags {
        if !tag.self_closing {
            let after = clean_xml[tag.end..].trim_start();
            if !after.starts_with("</assemblyIdentity>") {
                bail!("malformed XML: non-self-closing <assemblyIdentity> missing closing tag");
            }
        }
        results.push(parse_xml_attributes(
            &clean_xml[tag.attr_start..tag.attr_end],
        )?);
    }
    Ok(results)
}

pub(super) fn extract_element_text_values(clean_xml: &str, tag_name: &str) -> Result<Vec<String>> {
    let closing_tag = format!("</{tag_name}>");
    let tags = find_opening_tags(clean_xml, tag_name)?;
    let mut values = Vec::with_capacity(tags.len());

    for tag in tags {
        if tag.self_closing {
            continue;
        }
        let rest = &clean_xml[tag.end..];
        let Some(next_lt) = rest.find('<') else {
            bail!("malformed XML: unclosed <{tag_name}> element");
        };
        if !rest[next_lt..].starts_with(&closing_tag) {
            bail!("malformed XML: expected {closing_tag} closing <{tag_name}>");
        }
        values.push(rest[..next_lt].trim().to_owned());
    }

    Ok(values)
}
