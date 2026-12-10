//! CLDAP ping (MS-ADTS 6.3.3): an anonymous LDAP search over UDP 389 for the `Netlogon`
//! attribute of the root DSE. Every DC answers it (it is how clients find a DC), with the
//! NetBIOS domain name, the DC's NetBIOS name, the forest and the site.

use anyhow::{Context, Result, bail};
use std::net::UdpSocket;
use std::time::Duration;

/// What the DC's `NETLOGON_SAM_LOGON_RESPONSE_EX` says.
#[derive(Debug, Default, PartialEq, Clone)]
pub struct Netlogon {
    pub forest: String,
    pub dns_domain: String,
    pub dc_fqdn: String,
    pub netbios_domain: String,
    pub dc_netbios: String,
    pub site: String,
}

// ------------------------------------------------------------------ request

/// BER tag-length-value (definite length, short or long form).
fn tlv(tag: u8, content: &[u8]) -> Vec<u8> {
    let mut out = vec![tag];
    let n = content.len();
    if n < 0x80 {
        out.push(n as u8);
    } else {
        let bytes: Vec<u8> = n.to_be_bytes().into_iter().skip_while(|&b| b == 0).collect();
        out.push(0x80 | bytes.len() as u8);
        out.extend(bytes);
    }
    out.extend_from_slice(content);
    out
}

/// `searchRequest` for `(&(DnsDomain=<domain>)(NtVer=6))`, attribute `Netlogon`, base "" scope base.
/// NtVer 6 (V5 | V5EX) asks for the `_EX` response.
pub fn request(message_id: u8, domain: &str) -> Vec<u8> {
    let eq = |attr: &str, val: &[u8]| tlv(0xa3, &[tlv(0x04, attr.as_bytes()), tlv(0x04, val)].concat());
    let filter = tlv(0xa0, &[eq("DnsDomain", domain.as_bytes()), eq("NtVer", &[6, 0, 0, 0])].concat());
    let search = [
        tlv(0x04, b""),      // baseObject
        tlv(0x0a, &[0]),     // scope: baseObject
        tlv(0x0a, &[0]),     // derefAliases: never
        tlv(0x02, &[0]),     // sizeLimit
        tlv(0x02, &[0]),     // timeLimit
        tlv(0x01, &[0]),     // typesOnly: false
        filter,
        tlv(0x30, &tlv(0x04, b"Netlogon")), // attributes
    ]
    .concat();
    tlv(0x30, &[tlv(0x02, &[message_id]), tlv(0x63, &search)].concat())
}

// ------------------------------------------------------------------ response

/// One BER element at `pos`: (tag, content, position after it).
fn read_tlv(buf: &[u8], pos: usize) -> Result<(u8, &[u8], usize)> {
    let tag = *buf.get(pos).context("truncated BER tag")?;
    let first = *buf.get(pos + 1).context("truncated BER length")? as usize;
    let (len, start) = if first < 0x80 {
        (first, pos + 2)
    } else {
        let n = first & 0x7f;
        if n == 0 || n > 4 {
            bail!("unsupported BER length");
        }
        let bytes = buf.get(pos + 2..pos + 2 + n).context("truncated BER length")?;
        (bytes.iter().fold(0usize, |a, &b| (a << 8) | b as usize), pos + 2 + n)
    };
    let content = buf.get(start..start + len).context("truncated BER content")?;
    Ok((tag, content, start + len))
}

/// The `Netlogon` value of the first `searchResEntry` in a CLDAP reply.
fn netlogon_value(reply: &[u8]) -> Result<&[u8]> {
    let (tag, msg, _) = read_tlv(reply, 0)?;
    if tag != 0x30 {
        bail!("not an LDAP message");
    }
    let (_, _, pos) = read_tlv(msg, 0)?; // messageID
    let (op, entry, _) = read_tlv(msg, pos)?;
    if op != 0x64 {
        bail!("no search result entry (the DC did not answer for this domain)");
    }
    let (_, _, pos) = read_tlv(entry, 0)?; // objectName
    let (_, attrs, _) = read_tlv(entry, pos)?;
    let mut p = 0;
    while p < attrs.len() {
        let (_, attr, next) = read_tlv(attrs, p)?;
        let (_, name, vpos) = read_tlv(attr, 0)?;
        if name.eq_ignore_ascii_case(b"Netlogon") {
            let (_, vals, _) = read_tlv(attr, vpos)?;
            let (_, v, _) = read_tlv(vals, 0)?;
            return Ok(v);
        }
        p = next;
    }
    bail!("reply has no Netlogon attribute")
}

/// An RFC 1035 name at `pos` (labels, compression pointers relative to the structure start):
/// (dotted name, position after it).
fn read_name(buf: &[u8], mut pos: usize) -> Result<(String, usize)> {
    let mut labels: Vec<String> = Vec::new();
    let mut after = None;
    for _ in 0..64 {
        let len = *buf.get(pos).context("truncated name")? as usize;
        if len == 0 {
            return Ok((labels.join("."), after.unwrap_or(pos + 1)));
        }
        if len & 0xc0 == 0xc0 {
            let lo = *buf.get(pos + 1).context("truncated name pointer")? as usize;
            after.get_or_insert(pos + 2);
            pos = ((len & 0x3f) << 8) | lo;
            continue;
        }
        let label = buf.get(pos + 1..pos + 1 + len).context("truncated label")?;
        labels.push(String::from_utf8_lossy(label).into_owned());
        pos += 1 + len;
    }
    bail!("name pointer loop")
}

/// `NETLOGON_SAM_LOGON_RESPONSE_EX`: opcode, Sbz, flags, domain GUID, then eight names.
pub fn parse_netlogon(v: &[u8]) -> Result<Netlogon> {
    let opcode = u16::from_le_bytes([*v.first().context("empty Netlogon")?, *v.get(1).context("short Netlogon")?]);
    if opcode != 23 && opcode != 25 {
        bail!("unexpected Netlogon opcode {opcode}");
    }
    let mut pos = 24;
    let mut names = Vec::new();
    for _ in 0..7 {
        let (n, next) = read_name(v, pos)?;
        names.push(n);
        pos = next;
    }
    Ok(Netlogon {
        forest: names[0].clone(),
        dns_domain: names[1].clone(),
        dc_fqdn: names[2].clone(),
        netbios_domain: names[3].clone(),
        dc_netbios: names[4].clone(),
        site: names[6].clone(),
    })
}

pub fn parse_reply(reply: &[u8]) -> Result<Netlogon> {
    parse_netlogon(netlogon_value(reply)?)
}

/// Sends the ping to `ip` (UDP 389) and waits 2 s for the answer. Blocking.
pub fn ping(ip: &str, domain: &str) -> Result<Netlogon> {
    let addr: std::net::IpAddr = ip.parse().with_context(|| format!("not an IP address: {ip}"))?;
    let sock = UdpSocket::bind(if addr.is_ipv4() { "0.0.0.0:0" } else { "[::]:0" })?;
    sock.set_read_timeout(Some(Duration::from_secs(2)))?;
    sock.send_to(&request(1, domain), (addr, 389)).with_context(|| format!("CLDAP ping to {ip}"))?;
    let mut buf = [0u8; 4096];
    let n = sock.recv(&mut buf).with_context(|| format!("no CLDAP answer from {ip}"))?;
    parse_reply(&buf[..n])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn name(s: &str) -> Vec<u8> {
        let mut out = Vec::new();
        for l in s.split('.').filter(|l| !l.is_empty()) {
            out.push(l.len() as u8);
            out.extend_from_slice(l.as_bytes());
        }
        out.push(0);
        out
    }

    /// A DC's answer: the domain name points back at the forest name (compression).
    fn reply() -> Vec<u8> {
        let mut nl = vec![23, 0, 0, 0, 0xfc, 0x03, 0, 0];
        nl.extend([0u8; 16]); // domain GUID
        let forest_at = nl.len();
        nl.extend(name("corp.local"));
        nl.extend([0xc0, forest_at as u8]); // DnsDomainName = forest
        nl.extend(name("dc01.corp.local"));
        nl.extend(name("CORP"));
        nl.extend(name("DC01"));
        nl.extend(name("")); // UserName
        nl.extend(name("Default-First-Site-Name"));
        nl.extend(name("Default-First-Site-Name"));
        let attr = tlv(0x30, &[tlv(0x04, b"netlogon"), tlv(0x31, &tlv(0x04, &nl))].concat());
        let entry = tlv(0x64, &[tlv(0x04, b""), tlv(0x30, &attr)].concat());
        let done = tlv(0x30, &[tlv(0x02, &[1]), tlv(0x65, &[tlv(0x0a, &[0]), tlv(0x04, b""), tlv(0x04, b"")].concat())].concat());
        [tlv(0x30, &[tlv(0x02, &[1]), entry].concat()), done].concat()
    }

    #[test]
    fn parses_a_dc_answer() {
        let n = parse_reply(&reply()).unwrap();
        assert_eq!(
            n,
            Netlogon {
                forest: "corp.local".into(),
                dns_domain: "corp.local".into(),
                dc_fqdn: "dc01.corp.local".into(),
                netbios_domain: "CORP".into(),
                dc_netbios: "DC01".into(),
                site: "Default-First-Site-Name".into(),
            }
        );
        // Only a done message (wrong domain): no entry.
        let done = tlv(0x30, &[tlv(0x02, &[1]), tlv(0x65, &[tlv(0x0a, &[0]), tlv(0x04, b""), tlv(0x04, b"")].concat())].concat());
        assert!(parse_reply(&done).is_err());
        assert!(parse_reply(&reply()[..20]).is_err());
    }

    /// A reply encoded by impacket (pyasn1, long-form lengths), and the request bytes impacket
    /// produces for the same search: an independent check of both directions.
    #[test]
    fn matches_impacket() {
        let hex = |s: &str| (0..s.len()).step_by(2).map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap()).collect::<Vec<u8>>();
        let reply = hex("30819202010164818c040030818730818404086e65746c6f676f6e3178047617000000fc0300000000000000000000000000000000000004636f7270056c6f63616c00c018046463303104636f7270056c6f63616c0004434f525000044443303100001744656661756c742d46697273742d536974652d4e616d65001744656661756c742d46697273742d536974652d4e616d6500300c02010165070a010004000400");
        let n = parse_reply(&reply).unwrap();
        assert_eq!((n.netbios_domain.as_str(), n.dc_netbios.as_str(), n.dns_domain.as_str()), ("CORP", "DC01", "corp.local"));
        let impacket_request = hex(
            "304c020101634704000a01000a0100020100020100010100a028a3170409446e73446f6d61696e040a636f72702e6c6f63616ca30d04054e74566572040406000000300a04084e65746c6f676f6e",
        );
        assert_eq!(request(1, "corp.local"), impacket_request);
    }

    #[test]
    fn request_encodes_the_filter() {
        let r = request(1, "corp.local");
        // Known-good bytes of the start: message, id 1, searchRequest.
        assert_eq!(&r[..2], &[0x30, (r.len() - 2) as u8]);
        assert_eq!(&r[2..5], &[0x02, 0x01, 0x01]);
        assert_eq!(r[5], 0x63);
        let has = |needle: &[u8]| r.windows(needle.len()).any(|w| w == needle);
        assert!(has(&[0x04, 0x09, b'D', b'n', b's', b'D', b'o', b'm', b'a', b'i', b'n', 0x04, 0x0a]));
        assert!(has(&[0x04, 0x05, b'N', b't', b'V', b'e', b'r', 0x04, 0x04, 6, 0, 0, 0]));
        assert!(has(&[0x30, 0x0a, 0x04, 0x08, b'N', b'e', b't', b'l', b'o', b'g', b'o', b'n']));
        // Long names use the long length form and still parse as one message.
        let long = request(2, &"a".repeat(200));
        let (tag, _, end) = read_tlv(&long, 0).unwrap();
        assert_eq!((tag, end), (0x30, long.len()));
        // Pointer loops do not hang.
        assert!(read_name(&[0xc0, 0x00], 0).is_err());
    }
}
