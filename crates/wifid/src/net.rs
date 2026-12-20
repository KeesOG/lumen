//! Addresses and routes through the kernel's routing netlink (D14, D76): what `ip addr add` and `ip route add` send.
//! The kernel's answers are read with checked reads only.
use std::io::{Read, Write};
use std::net::Ipv4Addr;

const NLMSG_ERROR: u16 = 2;
const RTM_NEWADDR: u16 = 20;
const RTM_DELADDR: u16 = 21;
const RTM_NEWROUTE: u16 = 24;
const NLM_F_REQUEST: u16 = 1;
const NLM_F_ACK: u16 = 4;
const NLM_F_REPLACE: u16 = 0x100;
const NLM_F_CREATE: u16 = 0x400;
const AF_INET: u8 = 2;
const IFA_ADDRESS: u16 = 1;
const IFA_LOCAL: u16 = 2;
const IFA_BROADCAST: u16 = 4;
const RTA_GATEWAY: u16 = 5;
const RTA_OIF: u16 = 4;
const RT_TABLE_MAIN: u8 = 254;
const RTPROT_DHCP: u8 = 16;
const RT_SCOPE_UNIVERSE: u8 = 0;
const RTN_UNICAST: u8 = 1;

/// The interface's kernel index.
pub fn index(iface: &str) -> Result<u32, String> {
    let p = format!("/sys/class/net/{iface}/ifindex");
    std::fs::read_to_string(&p).ok().and_then(|s| s.trim().parse().ok()).ok_or_else(|| format!("{p}: unreadable"))
}

/// The interface's hardware address.
pub fn mac(iface: &str) -> Result<[u8; 6], String> {
    let p = format!("/sys/class/net/{iface}/address");
    let s = std::fs::read_to_string(&p).map_err(|e| format!("{p}: {e}"))?;
    let v: Vec<u8> = s.trim().split(':').filter_map(|h| u8::from_str_radix(h, 16).ok()).collect();
    v.try_into().map_err(|_| format!("{p}: not a hardware address"))
}

/// `address/prefix` on interface `index` (replacing it if it is there).
pub fn add_address(index: u32, address: Ipv4Addr, prefix: u8) -> Result<(), String> {
    let mut m = Msg::new(RTM_NEWADDR, NLM_F_CREATE | NLM_F_REPLACE);
    m.addr_head(prefix, index);
    m.attr(IFA_LOCAL, &address.octets());
    m.attr(IFA_ADDRESS, &address.octets());
    let host = u32::MAX.checked_shr(u32::from(prefix)).unwrap_or(0);
    m.attr(IFA_BROADCAST, &Ipv4Addr::from(u32::from(address) | host).octets());
    m.send().map_err(|e| format!("address {address}/{prefix}: {e}"))
}

/// Takes `address/prefix` off interface `index` (its routes go with it).
pub fn remove_address(index: u32, address: Ipv4Addr, prefix: u8) -> Result<(), String> {
    let mut m = Msg::new(RTM_DELADDR, 0);
    m.addr_head(prefix, index);
    m.attr(IFA_LOCAL, &address.octets());
    m.send().map_err(|e| format!("remove {address}/{prefix}: {e}"))
}

/// The default route through `gateway` on interface `index`.
pub fn default_route(index: u32, gateway: Ipv4Addr) -> Result<(), String> {
    let mut m = Msg::new(RTM_NEWROUTE, NLM_F_CREATE | NLM_F_REPLACE);
    // rtmsg: family, dst_len, src_len, tos, table, protocol, scope, type, flags.
    m.0.extend_from_slice(&[AF_INET, 0, 0, 0, RT_TABLE_MAIN, RTPROT_DHCP, RT_SCOPE_UNIVERSE, RTN_UNICAST]);
    m.0.extend_from_slice(&0u32.to_ne_bytes());
    m.attr(RTA_GATEWAY, &gateway.octets());
    m.attr(RTA_OIF, &index.to_ne_bytes());
    m.send().map_err(|e| format!("default route via {gateway}: {e}"))
}

struct Msg(Vec<u8>);

impl Msg {
    fn new(kind: u16, flags: u16) -> Msg {
        // nlmsghdr: length (set when sent), type, flags, sequence, port.
        let mut v = vec![0u8; 4];
        v.extend_from_slice(&kind.to_ne_bytes());
        v.extend_from_slice(&(flags | NLM_F_REQUEST | NLM_F_ACK).to_ne_bytes());
        v.extend_from_slice(&1u32.to_ne_bytes());
        v.extend_from_slice(&[0; 4]);
        Msg(v)
    }

    /// ifaddrmsg: family, prefix length, flags, scope, interface index.
    fn addr_head(&mut self, prefix: u8, index: u32) {
        self.0.extend_from_slice(&[AF_INET, prefix, 0, RT_SCOPE_UNIVERSE]);
        self.0.extend_from_slice(&index.to_ne_bytes());
    }

    fn attr(&mut self, kind: u16, v: &[u8]) {
        let len = 4 + v.len();
        self.0.extend_from_slice(&(len as u16).to_ne_bytes());
        self.0.extend_from_slice(&kind.to_ne_bytes());
        self.0.extend_from_slice(v);
        self.0.resize(self.0.len().next_multiple_of(4), 0);
    }

    /// Sends it and reads the kernel's acknowledgement.
    fn send(mut self) -> Result<(), String> {
        let len = self.0.len() as u32;
        if let Some(first) = self.0.first_chunk_mut::<4>() {
            *first = len.to_ne_bytes();
        }
        let mut sock = std::fs::File::from(lsys::route_socket().map_err(|e| e.to_string())?);
        sock.write_all(&self.0).map_err(|e| e.to_string())?;
        let mut buf = [0u8; 512];
        let n = sock.read(&mut buf).map_err(|e| e.to_string())?;
        ack(buf.get(..n).unwrap_or_default())
    }
}

/// The kernel's answer: an error message whose code is 0 (done) or -errno.
fn ack(b: &[u8]) -> Result<(), String> {
    let kind = u16::from_ne_bytes(b.get(4..6).and_then(|s| s.try_into().ok()).ok_or("short answer")?);
    if kind != NLMSG_ERROR {
        return Err(format!("unexpected answer {kind}"));
    }
    let code = i32::from_ne_bytes(b.get(16..20).and_then(|s| s.try_into().ok()).ok_or("short answer")?);
    match code {
        0 => Ok(()),
        c => Err(std::io::Error::from_raw_os_error(c.checked_neg().unwrap_or(c)).to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kernel_answers() {
        let mut ok = vec![0u8; 36];
        ok[4..6].copy_from_slice(&NLMSG_ERROR.to_ne_bytes());
        assert_eq!(ack(&ok), Ok(()));
        ok[16..20].copy_from_slice(&(-17i32).to_ne_bytes());
        assert!(ack(&ok).unwrap_err().contains("exists"));
        ok[16..20].copy_from_slice(&i32::MIN.to_ne_bytes());
        assert!(ack(&ok).is_err(), "no overflow");
        assert!(ack(&[]).is_err());
        assert!(ack(&ok[..10]).is_err());
        ok[4..6].copy_from_slice(&3u16.to_ne_bytes());
        assert!(ack(&ok).is_err());
    }

    #[test]
    fn a_message_is_padded_and_sized() {
        let mut m = Msg::new(RTM_NEWADDR, 0);
        m.addr_head(24, 5);
        m.attr(IFA_LOCAL, &[10, 0, 0, 2]);
        m.attr(9, &[1]);
        assert_eq!(m.0.len() % 4, 0);
        assert_eq!(m.0.len(), 16 + 8 + 8 + 8);
    }
}
