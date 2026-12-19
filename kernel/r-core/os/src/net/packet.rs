//! Minimal Ethernet II / ARP / IPv4 / ICMP / TCP frame parsing and serialization.

/// Ethernet header length in bytes.
pub const ETH_HDR_LEN: usize = 14;
/// EtherType for IPv4.
pub const ETH_TYPE_IPV4: u16 = 0x0800;
/// EtherType for ARP.
pub const ETH_TYPE_ARP: u16 = 0x0806;
/// Broadcast Ethernet MAC address.
pub const BROADCAST_MAC: [u8; 6] = [0xff; 6];

/// IPv4 protocol number for ICMP.
pub const IP_PROTO_ICMP: u8 = 1;
/// IPv4 protocol number for TCP.
pub const IP_PROTO_TCP: u8 = 6;

/// ARP request opcode.
pub const ARP_OP_REQUEST: u16 = 1;
/// ARP reply opcode.
pub const ARP_OP_REPLY: u16 = 2;

/// ICMP Echo Reply message type.
pub const ICMP_ECHO_REPLY: u8 = 0;
/// ICMP Echo Request message type.
pub const ICMP_ECHO_REQUEST: u8 = 8;

/// TCP FIN flag bit.
pub const TCP_FIN: u8 = 0x01;
/// TCP SYN flag bit.
pub const TCP_SYN: u8 = 0x02;
/// TCP RST flag bit.
pub const TCP_RST: u8 = 0x04;
/// TCP PSH flag bit.
pub const TCP_PSH: u8 = 0x08;
/// TCP ACK flag bit.
pub const TCP_ACK: u8 = 0x10;

/// Maximum TCP segment payload emitted over standard 1500-byte Ethernet MTU.
pub const TCP_MSS: usize = 1460;

/// Parsed Ethernet II header.
#[derive(Clone, Copy, Debug)]
pub struct EthHeader<'a> {
    /// Destination MAC address.
    pub dst: [u8; 6],
    /// Source MAC address.
    pub src: [u8; 6],
    /// EtherType in host byte order.
    pub ethertype: u16,
    /// Remaining frame payload.
    pub payload: &'a [u8],
}

/// Parsed Ethernet/IPv4 ARP packet.
#[derive(Clone, Copy, Debug)]
pub struct ArpPacket {
    /// ARP opcode (`1` = request, `2` = reply).
    pub op: u16,
    /// Sender hardware address.
    pub sha: [u8; 6],
    /// Sender IPv4 address.
    pub spa: [u8; 4],
    /// Target hardware address.
    pub tha: [u8; 6],
    /// Target IPv4 address.
    pub tpa: [u8; 4],
}

/// Parsed IPv4 packet.
#[derive(Clone, Copy, Debug)]
pub struct Ipv4Packet<'a> {
    /// Source IPv4 address.
    pub src: [u8; 4],
    /// Destination IPv4 address.
    pub dst: [u8; 4],
    /// Upper-layer protocol number.
    pub proto: u8,
    /// Slice containing only the IPv4 payload.
    pub payload: &'a [u8],
}

/// Parsed TCP segment.
#[derive(Clone, Copy, Debug)]
pub struct TcpSegment<'a> {
    /// Source port (host byte order).
    pub src_port: u16,
    /// Destination port (host byte order).
    pub dst_port: u16,
    /// Sequence number (host byte order).
    pub seq: u32,
    /// Acknowledgment number (host byte order).
    pub ack: u32,
    /// Control flags byte.
    pub flags: u8,
    /// Receive window (host byte order).
    pub window: u16,
    /// Advertised MSS option, if present.
    pub mss: Option<u16>,
    /// Segment payload slice.
    pub payload: &'a [u8],
}

#[inline]
fn read_be_u16(b: &[u8], off: usize) -> u16 {
    u16::from_be_bytes([b[off], b[off + 1]])
}

#[inline]
fn read_be_u32(b: &[u8], off: usize) -> u32 {
    u32::from_be_bytes([b[off], b[off + 1], b[off + 2], b[off + 3]])
}

#[inline]
fn copy_mac(b: &[u8], off: usize) -> [u8; 6] {
    [b[off], b[off + 1], b[off + 2], b[off + 3], b[off + 4], b[off + 5]]
}

#[inline]
fn copy_ip(b: &[u8], off: usize) -> [u8; 4] {
    [b[off], b[off + 1], b[off + 2], b[off + 3]]
}

/// Compute RFC 1071 ones'-complement Internet checksum over a contiguous slice.
pub fn internet_checksum(data: &[u8]) -> u16 {
    let mut sum = 0u32;
    let mut i = 0usize;
    while i + 1 < data.len() {
        sum = sum.wrapping_add(u16::from_be_bytes([data[i], data[i + 1]]) as u32);
        i += 2;
    }
    if i < data.len() {
        sum = sum.wrapping_add((data[i] as u32) << 8);
    }
    while (sum >> 16) != 0 {
        sum = (sum & 0xffff) + (sum >> 16);
    }
    !(sum as u16)
}

/// Compute TCP checksum including the IPv4 pseudo-header.
pub fn tcp_checksum(src_ip: [u8; 4], dst_ip: [u8; 4], tcp_bytes: &[u8]) -> u16 {
    let mut sum = 0u32;
    sum = sum.wrapping_add(u16::from_be_bytes([src_ip[0], src_ip[1]]) as u32);
    sum = sum.wrapping_add(u16::from_be_bytes([src_ip[2], src_ip[3]]) as u32);
    sum = sum.wrapping_add(u16::from_be_bytes([dst_ip[0], dst_ip[1]]) as u32);
    sum = sum.wrapping_add(u16::from_be_bytes([dst_ip[2], dst_ip[3]]) as u32);
    sum = sum.wrapping_add(IP_PROTO_TCP as u32);
    sum = sum.wrapping_add(tcp_bytes.len() as u32);
    let mut i = 0usize;
    while i + 1 < tcp_bytes.len() {
        sum = sum.wrapping_add(u16::from_be_bytes([tcp_bytes[i], tcp_bytes[i + 1]]) as u32);
        i += 2;
    }
    if i < tcp_bytes.len() {
        sum = sum.wrapping_add((tcp_bytes[i] as u32) << 8);
    }
    while (sum >> 16) != 0 {
        sum = (sum & 0xffff) + (sum >> 16);
    }
    !(sum as u16)
}

/// Parse an Ethernet II frame header.
pub fn parse_eth(frame: &[u8]) -> Option<EthHeader<'_>> {
    if frame.len() < ETH_HDR_LEN {
        return None;
    }
    Some(EthHeader {
        dst: copy_mac(frame, 0),
        src: copy_mac(frame, 6),
        ethertype: read_be_u16(frame, 12),
        payload: &frame[ETH_HDR_LEN..],
    })
}

/// Parse an Ethernet/IPv4 ARP packet.
pub fn parse_arp(data: &[u8]) -> Option<ArpPacket> {
    if data.len() < 28 {
        return None;
    }
    let htype = read_be_u16(data, 0);
    let ptype = read_be_u16(data, 2);
    let hlen = data[4];
    let plen = data[5];
    if htype != 1 || ptype != ETH_TYPE_IPV4 || hlen != 6 || plen != 4 {
        return None;
    }
    Some(ArpPacket {
        op: read_be_u16(data, 6),
        sha: copy_mac(data, 8),
        spa: copy_ip(data, 14),
        tha: copy_mac(data, 18),
        tpa: copy_ip(data, 24),
    })
}

/// Parse and validate an IPv4 packet header.
pub fn parse_ipv4(data: &[u8]) -> Option<Ipv4Packet<'_>> {
    if data.len() < 20 {
        return None;
    }
    let ver = data[0] >> 4;
    let ihl = ((data[0] & 0x0f) as usize) * 4;
    if ver != 4 || ihl < 20 || data.len() < ihl {
        return None;
    }
    let total_len = read_be_u16(data, 2) as usize;
    if total_len < ihl || data.len() < total_len {
        return None;
    }
    if internet_checksum(&data[..ihl]) != 0 {
        return None;
    }
    // Reject fragmented IPv4 datagrams cleanly (`MF` or non-zero fragment offset).
    let frag = read_be_u16(data, 6);
    if (frag & 0x3fff) != 0 {
        return None;
    }
    Some(Ipv4Packet {
        src: copy_ip(data, 12),
        dst: copy_ip(data, 16),
        proto: data[9],
        payload: &data[ihl..total_len],
    })
}

/// Parse a TCP header and optional MSS option from an IPv4 payload.
pub fn parse_tcp(data: &[u8]) -> Option<TcpSegment<'_>> {
    if data.len() < 20 {
        return None;
    }
    let hdr_len = ((data[12] >> 4) as usize) * 4;
    if hdr_len < 20 || data.len() < hdr_len {
        return None;
    }
    let mut mss = None;
    let mut opt = 20usize;
    while opt < hdr_len {
        let kind = data[opt];
        if kind == 0 {
            break;
        }
        if kind == 1 {
            opt += 1;
            continue;
        }
        if opt + 1 >= hdr_len {
            break;
        }
        let len = data[opt + 1] as usize;
        if len < 2 || opt + len > hdr_len {
            break;
        }
        if kind == 2 && len == 4 {
            mss = Some(read_be_u16(data, opt + 2));
        }
        opt += len;
    }
    Some(TcpSegment {
        src_port: read_be_u16(data, 0),
        dst_port: read_be_u16(data, 2),
        seq: read_be_u32(data, 4),
        ack: read_be_u32(data, 8),
        flags: data[13],
        window: read_be_u16(data, 14),
        mss,
        payload: &data[hdr_len..],
    })
}

/// Serialize an Ethernet II header into `out[..14]`.
pub fn write_eth_header(out: &mut [u8], dst: [u8; 6], src: [u8; 6], ethertype: u16) {
    out[0..6].copy_from_slice(&dst);
    out[6..12].copy_from_slice(&src);
    out[12..14].copy_from_slice(&ethertype.to_be_bytes());
}

/// Serialize a complete Ethernet II + ARP frame into `out`, returning total byte length (42).
pub fn build_arp_frame(
    out: &mut [u8],
    dst_mac: [u8; 6],
    src_mac: [u8; 6],
    op: u16,
    sha: [u8; 6],
    spa: [u8; 4],
    tha: [u8; 6],
    tpa: [u8; 4],
) -> usize {
    write_eth_header(out, dst_mac, src_mac, ETH_TYPE_ARP);
    let a = &mut out[ETH_HDR_LEN..ETH_HDR_LEN + 28];
    a[0..2].copy_from_slice(&1u16.to_be_bytes());
    a[2..4].copy_from_slice(&ETH_TYPE_IPV4.to_be_bytes());
    a[4] = 6;
    a[5] = 4;
    a[6..8].copy_from_slice(&op.to_be_bytes());
    a[8..14].copy_from_slice(&sha);
    a[14..18].copy_from_slice(&spa);
    a[18..24].copy_from_slice(&tha);
    a[24..28].copy_from_slice(&tpa);
    ETH_HDR_LEN + 28
}

/// Serialize an Ethernet II + IPv4 header with checksum into `out[..34]`.
pub fn write_eth_ipv4_header(
    out: &mut [u8],
    dst_mac: [u8; 6],
    src_mac: [u8; 6],
    src_ip: [u8; 4],
    dst_ip: [u8; 4],
    proto: u8,
    ip_id: u16,
    payload_len: usize,
) {
    write_eth_header(out, dst_mac, src_mac, ETH_TYPE_IPV4);
    let total_len = (20 + payload_len) as u16;
    let ip = &mut out[ETH_HDR_LEN..ETH_HDR_LEN + 20];
    ip[0] = 0x45; // IPv4, IHL=5 (20 bytes)
    ip[1] = 0;
    ip[2..4].copy_from_slice(&total_len.to_be_bytes());
    ip[4..6].copy_from_slice(&ip_id.to_be_bytes());
    ip[6..8].copy_from_slice(&0x4000u16.to_be_bytes()); // Don't Fragment
    ip[8] = 64; // TTL
    ip[9] = proto;
    ip[10] = 0;
    ip[11] = 0;
    ip[12..16].copy_from_slice(&src_ip);
    ip[16..20].copy_from_slice(&dst_ip);
    let csum = internet_checksum(&ip[..20]);
    ip[10..12].copy_from_slice(&csum.to_be_bytes());
}

/// Serialize a complete Ethernet II + IPv4 + TCP frame into `out`, returning total byte length.
#[allow(clippy::too_many_arguments)]
pub fn build_tcp_frame(
    out: &mut [u8],
    dst_mac: [u8; 6],
    src_mac: [u8; 6],
    src_ip: [u8; 4],
    dst_ip: [u8; 4],
    ip_id: u16,
    src_port: u16,
    dst_port: u16,
    seq: u32,
    ack: u32,
    flags: u8,
    window: u16,
    include_mss: bool,
    payload: &[u8],
) -> Option<usize> {
    let opt_len = if include_mss { 4 } else { 0 };
    let tcp_hdr_len = 20 + opt_len;
    let tcp_len = tcp_hdr_len + payload.len();
    let total = ETH_HDR_LEN + 20 + tcp_len;
    if total > out.len() {
        return None;
    }
    write_eth_ipv4_header(out, dst_mac, src_mac, src_ip, dst_ip, IP_PROTO_TCP, ip_id, tcp_len);
    let tcp = &mut out[ETH_HDR_LEN + 20..total];
    tcp[0..2].copy_from_slice(&src_port.to_be_bytes());
    tcp[2..4].copy_from_slice(&dst_port.to_be_bytes());
    tcp[4..8].copy_from_slice(&seq.to_be_bytes());
    tcp[8..12].copy_from_slice(&ack.to_be_bytes());
    tcp[12] = ((tcp_hdr_len / 4) as u8) << 4;
    tcp[13] = flags;
    tcp[14..16].copy_from_slice(&window.to_be_bytes());
    tcp[16] = 0;
    tcp[17] = 0;
    tcp[18] = 0;
    tcp[19] = 0;
    if include_mss {
        tcp[20] = 2; // Kind = MSS
        tcp[21] = 4; // Length = 4
        tcp[22..24].copy_from_slice(&(TCP_MSS as u16).to_be_bytes());
    }
    if !payload.is_empty() {
        tcp[tcp_hdr_len..tcp_len].copy_from_slice(payload);
    }
    let csum = tcp_checksum(src_ip, dst_ip, &tcp[..tcp_len]);
    tcp[16..18].copy_from_slice(&csum.to_be_bytes());
    Some(total)
}

/// Serialize a complete Ethernet II + IPv4 + ICMP Echo Reply frame into `out`.
pub fn build_icmp_echo_reply(
    out: &mut [u8],
    dst_mac: [u8; 6],
    src_mac: [u8; 6],
    src_ip: [u8; 4],
    dst_ip: [u8; 4],
    ip_id: u16,
    req_payload: &[u8],
) -> Option<usize> {
    let total = ETH_HDR_LEN + 20 + req_payload.len();
    if req_payload.len() < 8 || total > out.len() {
        return None;
    }
    write_eth_ipv4_header(
        out,
        dst_mac,
        src_mac,
        src_ip,
        dst_ip,
        IP_PROTO_ICMP,
        ip_id,
        req_payload.len(),
    );
    let icmp = &mut out[ETH_HDR_LEN + 20..total];
    icmp.copy_from_slice(req_payload);
    icmp[0] = ICMP_ECHO_REPLY;
    icmp[1] = 0;
    icmp[2] = 0;
    icmp[3] = 0;
    let csum = internet_checksum(icmp);
    icmp[2..4].copy_from_slice(&csum.to_be_bytes());
    Some(total)
}

/// Format an IPv4 address tuple cleanly as dotted decimal (e.g. `192.168.10.2`).
pub fn format_ip(ip: [u8; 4]) -> alloc::string::String {
    alloc::format!("{}.{}.{}.{}", ip[0], ip[1], ip[2], ip[3])
}

/// Parse a dotted-decimal IPv4 string such as `"192.168.10.2"`.
pub fn parse_ip(s: &str) -> Option<[u8; 4]> {
    let mut parts = s.trim().split('.');
    let mut out = [0u8; 4];
    for slot in &mut out {
        let seg = parts.next()?;
        *slot = seg.parse::<u8>().ok()?;
    }
    if parts.next().is_some() {
        return None;
    }
    Some(out)
}
