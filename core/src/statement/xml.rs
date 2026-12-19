//! CAMT.053 (ISO 20022 XML) and OFX/QFX (v1 SGML or v2 XML) with a minimal hand-written scanner.

use super::text::{parse_amount, parse_date};
use super::Row;
use crate::dates::Date;
use crate::err::{error, Result};
use crate::i18n::trf;

enum Token<'a> {
    /// Local name (namespace prefix dropped) and the raw attribute text.
    Open(&'a str, &'a str),
    Close(&'a str),
    Text(String),
}

fn local(name: &str) -> &str {
    name.rsplit(':').next().unwrap_or(name)
}

fn skip_past<'a>(s: &'a str, end: &str) -> &'a str {
    s.find(end).map_or("", |i| &s[i + end.len()..])
}

fn tokens(xml: &str) -> Vec<Token<'_>> {
    let mut out = Vec::new();
    let mut rest = xml;
    while !rest.is_empty() {
        if let Some(r) = rest.strip_prefix("<![CDATA[") {
            let end = r.find("]]>").unwrap_or(r.len());
            out.push(Token::Text(r[..end].trim().to_string()));
            rest = skip_past(r, "]]>");
        } else if rest.starts_with("<!--") {
            rest = skip_past(rest, "-->");
        } else if rest.starts_with("<?") || rest.starts_with("<!") {
            rest = skip_past(rest, ">");
        } else if let Some(r) = rest.strip_prefix('<') {
            let end = r.find('>').unwrap_or(r.len());
            let tag = r[..end].trim();
            rest = r.get(end + 1..).unwrap_or("");
            if let Some(name) = tag.strip_prefix('/') {
                out.push(Token::Close(local(name.trim())));
            } else {
                let body = tag.trim_end_matches('/');
                let (name, attrs) = body.split_once(char::is_whitespace).unwrap_or((body, ""));
                out.push(Token::Open(local(name), attrs));
                if tag.ends_with('/') {
                    out.push(Token::Close(local(name)));
                }
            }
        } else {
            let end = rest.find('<').unwrap_or(rest.len());
            let text = rest[..end].trim();
            if !text.is_empty() {
                out.push(Token::Text(unescape(text)));
            }
            rest = &rest[end..];
        }
    }
    out
}

/// Replaces `&amp; &lt; &gt; &quot; &apos; &#NNN; &#xHH;`; anything else stays as written.
pub(super) fn unescape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(i) = rest.find('&') {
        out.push_str(&rest[..i]);
        rest = &rest[i..];
        let entity = rest
            .find(';')
            .filter(|&e| e <= 10)
            .map(|e| (&rest[1..e], e));
        let decoded = entity.and_then(|(name, e)| {
            let c = match name {
                "amp" => '&',
                "lt" => '<',
                "gt" => '>',
                "quot" => '"',
                "apos" => '\'',
                _ => {
                    let n = name.strip_prefix('#')?;
                    let code = match n.strip_prefix(['x', 'X']) {
                        Some(hex) => u32::from_str_radix(hex, 16).ok()?,
                        None => n.parse().ok()?,
                    };
                    char::from_u32(code)?
                }
            };
            Some((c, e))
        });
        match decoded {
            Some((c, e)) => {
                out.push(c);
                rest = &rest[e + 1..];
            }
            None => {
                out.push('&');
                rest = &rest[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

fn attr(attrs: &str, name: &str) -> Option<String> {
    let at = attrs.find(&format!("{name}="))? + name.len() + 1;
    let quote = attrs[at..].chars().next()?;
    let value = &attrs[at + 1..];
    Some(unescape(&value[..value.find(quote)?]))
}

#[derive(Default)]
struct Entry {
    amount: Option<i64>,
    currency: Option<String>,
    credit: Option<bool>,
    booked: Option<Date>,
    value: Option<Date>,
    refs: [Option<String>; 3], // AcctSvcrRef, NtryRef, TxDtls/Refs/AcctSvcrRef
    remittance: Vec<String>,
    info: String,
    creditor: String,
    debtor: String,
    pending: bool,
}

pub(super) fn camt053(xml: &str) -> Result<Vec<Row>> {
    let (mut rows, mut path, mut entry) = (Vec::new(), Vec::<&str>::new(), None::<Entry>);
    for token in tokens(xml) {
        match token {
            Token::Open(name, attrs) => {
                path.push(name);
                if name == "Ntry" {
                    entry = Some(Entry::default());
                } else if let (Some(e), [.., "Ntry", "Amt"]) = (entry.as_mut(), &path[..]) {
                    e.currency = attr(attrs, "Ccy");
                }
            }
            Token::Close(name) => {
                if let Some(i) = path.iter().rposition(|p| *p == name) {
                    path.truncate(i);
                }
                if name == "Ntry" {
                    if let Some(e) = entry.take().filter(|e| !e.pending) {
                        rows.push(finish(e, rows.len() + 1)?);
                    }
                }
            }
            Token::Text(text) => {
                let Some(e) = entry.as_mut() else { continue };
                let Some(at) = path.iter().rposition(|p| *p == "Ntry") else {
                    continue;
                };
                let rel = &path[at + 1..];
                match rel {
                    ["Amt"] => e.amount = parse_amount(&text),
                    ["CdtDbtInd"] => e.credit = Some(text == "CRDT"),
                    ["BookgDt", _] => e.booked = parse_date(&text),
                    ["ValDt", _] => e.value = parse_date(&text),
                    ["AcctSvcrRef"] => e.refs[0] = Some(text),
                    ["NtryRef"] => e.refs[1] = Some(text),
                    [.., "Refs", "AcctSvcrRef"] => e.refs[2] = Some(text),
                    ["Sts"] | ["Sts", "Cd"] => e.pending = text == "PDNG",
                    ["AddtlNtryInf"] => e.info = text,
                    [.., "RmtInf", "Ustrd"] => e.remittance.push(text),
                    _ => {
                        let party = rel
                            .iter()
                            .position(|p| *p == "RltdPties")
                            .map(|i| &rel[i + 1..]);
                        match party {
                            Some(["Cdtr", "Nm"] | ["Cdtr", "Pty", "Nm"]) => e.creditor = text,
                            Some(["Dbtr", "Nm"] | ["Dbtr", "Pty", "Nm"]) => e.debtor = text,
                            _ => {}
                        }
                    }
                }
            }
        }
    }
    Ok(rows)
}

fn finish(e: Entry, n: usize) -> Result<Row> {
    let bad = || {
        error!(trf(
            "Entry {0}: missing amount, date or credit/debit mark",
            &[&n]
        ))
    };
    let credit = e.credit.ok_or_else(bad)?;
    let amount = e.amount.ok_or_else(bad)?;
    let description = if e.remittance.is_empty() {
        e.info
    } else {
        e.remittance.join(" ")
    };
    Ok(Row {
        date: e.booked.or(e.value).ok_or_else(bad)?,
        amount: if credit { amount } else { -amount },
        payee: if credit { e.debtor } else { e.creditor },
        description,
        bank_id: e
            .refs
            .into_iter()
            .flatten()
            .find(|r| !r.is_empty() && r != "NOTPROVIDED"),
        balance: None,
        currency: e.currency,
    })
}

/// A leaf value `<TAG>value` (OFX v1 SGML has no closing tags; v2 XML does).
fn leaf(text: &str, tag: &str) -> Option<String> {
    let start = text.find(&format!("<{tag}>"))? + tag.len() + 2;
    let value = &text[start..];
    let value = unescape(value[..value.find('<').unwrap_or(value.len())].trim());
    (!value.is_empty()).then_some(value)
}

pub(super) fn ofx(text: &str) -> Result<Vec<Row>> {
    let currency = leaf(text, "CURDEF");
    let mut rows = Vec::new();
    for (n, block) in text.split("<STMTTRN>").skip(1).enumerate() {
        let block = block.split("</STMTTRN>").next().unwrap_or(block);
        let get = |tag| leaf(block, tag);
        let posted = get("DTPOSTED").unwrap_or_default();
        let date = posted.get(..8).and_then(parse_date).ok_or_else(|| {
            error!(trf(
                "Transaction {0}: invalid date '{1}'",
                &[&(n + 1), &posted]
            ))
        })?;
        let raw = get("TRNAMT").unwrap_or_default();
        let amount = parse_amount(&raw).ok_or_else(|| {
            error!(trf(
                "Transaction {0}: invalid amount '{1}'",
                &[&(n + 1), &raw]
            ))
        })?;
        rows.push(Row {
            date,
            amount,
            payee: get("NAME").unwrap_or_default(),
            description: get("MEMO").unwrap_or_default(),
            bank_id: get("FITID"),
            balance: None,
            currency: currency.clone(),
        });
    }
    Ok(rows)
}

#[cfg(test)]
mod tests {
    use super::unescape;
    use crate::dates::ymd;
    use crate::statement::{parse, Preset};

    const CAMT: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<Document xmlns="urn:iso:std:iso:20022:tech:xsd:camt.053.001.08">
 <BkToCstmrStmt>
  <GrpHdr><MsgId>STMT-1</MsgId></GrpHdr>
  <Stmt>
   <Acct><Id><IBAN>PL61109010140000071219812874</IBAN></Id><Ccy>PLN</Ccy></Acct>
   <Bal><Amt Ccy="PLN">1000.00</Amt><CdtDbtInd>CRDT</CdtDbtInd></Bal>
   <Ntry>
    <NtryRef>E-1</NtryRef>
    <Amt Ccy="PLN">45.99</Amt>
    <CdtDbtInd>DBIT</CdtDbtInd>
    <Sts><Cd>BOOK</Cd></Sts>
    <BookgDt><Dt>2024-01-05</Dt></BookgDt>
    <ValDt><Dt>2024-01-04</Dt></ValDt>
    <AcctSvcrRef>BANK-REF-001</AcctSvcrRef>
    <NtryDtls><TxDtls>
     <Amt Ccy="EUR">10.00</Amt>
     <RltdPties>
      <Dbtr><Pty><Nm>Jan Kowalski</Nm></Pty></Dbtr>
      <Cdtr><Pty><Nm>Sklep &quot;Pod Lipą&quot; &amp; S-ka</Nm></Pty></Cdtr>
      <UltmtCdtr><Pty><Nm>Not this one</Nm></Pty></UltmtCdtr>
     </RltdPties>
     <RmtInf><Ustrd>Faktura FV/1/2024</Ustrd><Ustrd>zakupy &#261;&#x119;</Ustrd></RmtInf>
    </TxDtls></NtryDtls>
   </Ntry>
   <Ntry>
    <NtryRef>E-2</NtryRef>
    <Amt Ccy="PLN">5000.00</Amt>
    <CdtDbtInd>CRDT</CdtDbtInd>
    <ValDt><DtTm>2024-01-10T08:00:00</DtTm></ValDt>
    <NtryDtls><TxDtls><RltdPties><Dbtr><Nm>FIRMA SP. Z O.O.</Nm></Dbtr><Cdtr><Nm>Me</Nm></Cdtr></RltdPties>
     <RmtInf><Ustrd><![CDATA[Wynagrodzenie <01/2024>]]></Ustrd></RmtInf></TxDtls></NtryDtls>
   </Ntry>
   <Ntry>
    <Amt Ccy="PLN">1.00</Amt><CdtDbtInd>DBIT</CdtDbtInd><Sts>PDNG</Sts>
    <BookgDt><Dt>2024-01-11</Dt></BookgDt>
   </Ntry>
   <Ntry><Amt Ccy="PLN">2.00</Amt><CdtDbtInd>DBIT</CdtDbtInd><BookgDt><Dt>2024-01-12</Dt></BookgDt><AddtlNtryInf>Opłata</AddtlNtryInf></Ntry>
  </Stmt>
 </BkToCstmrStmt>
</Document>"#;

    #[test]
    fn camt053_entries() {
        let r = parse(CAMT.as_bytes(), Preset::Auto).unwrap();
        assert_eq!(r.len(), 3, "the pending entry is skipped");
        assert_eq!((r[0].date, r[0].amount), (ymd(2024, 1, 5), -45_99));
        assert_eq!(r[0].payee, "Sklep \"Pod Lipą\" & S-ka");
        assert_eq!(r[0].description, "Faktura FV/1/2024 zakupy ąę");
        assert_eq!(r[0].bank_id.as_deref(), Some("BANK-REF-001"));
        assert_eq!(r[0].currency.as_deref(), Some("PLN"));
        assert_eq!((r[1].date, r[1].amount), (ymd(2024, 1, 10), 5000_00));
        assert_eq!(r[1].payee, "FIRMA SP. Z O.O.");
        assert_eq!(r[1].description, "Wynagrodzenie <01/2024>");
        assert_eq!(r[1].bank_id.as_deref(), Some("E-2"));
        assert_eq!(
            (r[2].description.as_str(), r[2].bank_id.clone()),
            ("Opłata", None)
        );
        let broken = CAMT.replace("<CdtDbtInd>DBIT</CdtDbtInd>\n    <Sts>", "<Sts>");
        let e = parse(broken.as_bytes(), Preset::Auto).unwrap_err();
        assert_eq!(
            e.to_string(),
            "Entry 1: missing amount, date or credit/debit mark"
        );
    }

    #[test]
    fn ofx_sgml_and_xml() {
        let sgml = "OFXHEADER:100\r\nDATA:OFXSGML\r\nVERSION:102\r\nCHARSET:1252\r\n\r\n<OFX>\r\n<BANKMSGSRSV1><STMTTRNRS><STMTRS>\r\n<CURDEF>PLN\r\n<BANKTRANLIST>\r\n<DTSTART>20240101\r\n\
<STMTTRN>\r\n<TRNTYPE>DEBIT\r\n<DTPOSTED>20240105120000[+1:CET]\r\n<TRNAMT>-45.99\r\n<FITID>2024010501\r\n<NAME>M&S FOOD\r\n<MEMO>Card payment\r\n</STMTTRN>\r\n\
<STMTTRN>\r\n<TRNTYPE>CREDIT\r\n<DTPOSTED>20240110\r\n<TRNAMT>5000.00\r\n<FITID>2024011001\r\n<NAME>Employer &amp; Co\r\n</STMTTRN>\r\n\
</BANKTRANLIST></STMTRS></STMTTRNRS></BANKMSGSRSV1></OFX>\r\n";
        let r = parse(sgml.as_bytes(), Preset::Auto).unwrap();
        assert_eq!(r.len(), 2);
        assert_eq!((r[0].date, r[0].amount), (ymd(2024, 1, 5), -45_99));
        assert_eq!(
            (r[0].payee.as_str(), r[0].description.as_str()),
            ("M&S FOOD", "Card payment")
        );
        assert_eq!(
            (r[0].bank_id.as_deref(), r[0].currency.as_deref()),
            (Some("2024010501"), Some("PLN"))
        );
        assert_eq!(
            (r[1].payee.as_str(), r[1].amount),
            ("Employer & Co", 5000_00)
        );

        let xml = r#"<?xml version="1.0" encoding="UTF-8"?><?OFX OFXHEADER="200" VERSION="220"?>
<OFX><BANKMSGSRSV1><STMTTRNRS><STMTRS><CURDEF>EUR</CURDEF><BANKTRANLIST>
<STMTTRN><TRNTYPE>DEBIT</TRNTYPE><DTPOSTED>20240302</DTPOSTED><TRNAMT>-3.20</TRNAMT><FITID>X9</FITID><NAME>Café</NAME></STMTTRN>
</BANKTRANLIST></STMTRS></STMTTRNRS></BANKMSGSRSV1></OFX>"#;
        let r = parse(xml.as_bytes(), Preset::Auto).unwrap();
        assert_eq!(
            (r[0].date, r[0].amount, r[0].payee.as_str()),
            (ymd(2024, 3, 2), -3_20, "Café")
        );
        assert_eq!(
            (r[0].bank_id.as_deref(), r[0].currency.as_deref()),
            (Some("X9"), Some("EUR"))
        );
        let e = parse(xml.replace("20240302", "2024").as_bytes(), Preset::Auto).unwrap_err();
        assert_eq!(e.to_string(), "Transaction 1: invalid date '2024'");
    }

    #[test]
    fn entities() {
        assert_eq!(
            unescape("a &amp; b &lt;c&gt; &quot;d&quot; &apos;e&apos; &#322;&#x142;"),
            "a & b <c> \"d\" 'e' łł"
        );
        assert_eq!(unescape("AT&T & &bogus; &#xZZ;"), "AT&T & &bogus; &#xZZ;");
    }
}
