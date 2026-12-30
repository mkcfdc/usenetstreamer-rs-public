//! Extract hostnames and expiration dates from DER certificates.

pub(super) fn der_tlv(b: &[u8], pos: usize) -> Option<(u8, usize, usize, usize)> {
    let tag = *b.get(pos)?;
    let first = *b.get(pos + 1)?;
    let (len, hdr) = if first < 0x80 {
        (first as usize, 2)
    } else {
        let n = (first & 0x7f) as usize;
        if n == 0 || n > 4 {
            return None;
        }
        let mut len = 0usize;
        for i in 0..n {
            len = (len << 8) | *b.get(pos + 2 + i)? as usize;
        }
        (len, 2 + n)
    };
    let start = pos + hdr;
    let end = start.checked_add(len)?;
    if end > b.len() {
        return None;
    }
    Some((tag, start, end, end))
}

pub(super) fn der_children(b: &[u8], start: usize, end: usize) -> Vec<(u8, usize, usize)> {
    let mut out = Vec::new();
    let mut pos = start;
    while pos < end {
        match der_tlv(b, pos) {
            Some((tag, s, e, next)) if next <= end => {
                out.push((tag, s, e));
                pos = next;
            }
            _ => break,
        }
    }
    out
}

/// First DNS subjectAltName, else the subject common name. Wildcards are skipped.
pub(super) fn cert_dns_name(der: &[u8]) -> Option<String> {
    // Certificate ::= SEQUENCE { tbsCertificate, signatureAlgorithm, signature }
    let (_, cs, ce, _) = der_tlv(der, 0)?;
    let tbs = der_children(der, cs, ce)
        .into_iter()
        .find(|c| c.0 == 0x30)?;
    let fields = der_children(der, tbs.1, tbs.2);
    // Optional [0] version, serial, signature, issuer, validity, subject, spki, ..., [3] extensions
    let subject_idx = if fields.first().map(|f| f.0) == Some(0xa0) {
        5
    } else {
        4
    };
    let mut san = None;
    let mut cn = None;
    for f in &fields {
        if f.0 == 0xa3 {
            let exts = der_children(der, f.1, f.2);
            let Some(list) = exts.first() else { continue };
            for ext in der_children(der, list.1, list.2) {
                let parts = der_children(der, ext.1, ext.2);
                let is_san = parts
                    .first()
                    .map(|p| p.0 == 0x06 && der[p.1..p.2] == [0x55, 0x1d, 0x11])
                    .unwrap_or(false);
                if !is_san {
                    continue;
                }
                let Some(oct) = parts.iter().find(|p| p.0 == 0x04) else {
                    continue;
                };
                let Some(seq) = der_tlv(der, oct.1) else {
                    continue;
                };
                for (tag, s, e) in der_children(der, seq.1, seq.2) {
                    if tag == 0x82 {
                        let name = String::from_utf8_lossy(&der[s..e]).to_string();
                        if !name.starts_with('*') {
                            san = Some(name);
                            break;
                        }
                    }
                }
            }
        }
    }
    if san.is_none() {
        if let Some(subject) = fields.get(subject_idx) {
            'outer: for rdn in der_children(der, subject.1, subject.2) {
                for atv in der_children(der, rdn.1, rdn.2) {
                    let parts = der_children(der, atv.1, atv.2);
                    if parts.len() == 2 && der[parts[0].1..parts[0].2] == [0x55, 0x04, 0x03] {
                        let v = String::from_utf8_lossy(&der[parts[1].1..parts[1].2]).to_string();
                        if !v.starts_with('*') {
                            cn = Some(v);
                        }
                        break 'outer;
                    }
                }
            }
        }
    }
    san.or(cn)
}

/// Extract the certificate's notAfter time from DER (UTCTime or GeneralizedTime).
pub(super) fn cert_not_after(der: &[u8]) -> Option<i64> {
    let (tag, cs, ce, _) = der_tlv(der, 0)?;
    if tag != 0x30 {
        return None;
    }
    let tbs = *der_children(der, cs, ce).first()?;
    if tbs.0 != 0x30 {
        return None;
    }
    let fields = der_children(der, tbs.1, tbs.2);
    let idx = if fields.first()?.0 == 0xa0 { 4 } else { 3 };
    let validity = *fields.get(idx)?;
    if validity.0 != 0x30 {
        return None;
    }
    let times = der_children(der, validity.1, validity.2);
    let &(tag, s, e) = times.get(1)?;
    let t = std::str::from_utf8(der.get(s..e)?).ok()?;
    let (year, rest) = match tag {
        0x17 if t.len() == 13 => {
            let yy: u32 = t.get(..2)?.parse().ok()?;
            (if yy >= 50 { 1900 + yy } else { 2000 + yy }, t.get(2..)?)
        }
        0x18 if t.len() == 15 => (t.get(..4)?.parse().ok()?, t.get(4..)?),
        _ => return None,
    };
    if !t.is_ascii() {
        return None;
    }
    chrono::DateTime::parse_from_rfc3339(&format!(
        "{:04}-{}-{}T{}:{}:{}{}",
        year,
        rest.get(0..2)?,
        rest.get(2..4)?,
        rest.get(4..6)?,
        rest.get(6..8)?,
        rest.get(8..10)?,
        rest.get(10..)?
    ))
    .ok()
    .map(|d| d.timestamp())
}
