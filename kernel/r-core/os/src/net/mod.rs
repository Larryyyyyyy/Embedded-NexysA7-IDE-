//! Lightweight zero-dependency Ethernet/ARP/IPv4/ICMP/TCP stack for Nexys A7 (`eth0@60020000`).
//!
//! Designed to run completely offline inside `r-core` without external crates:
//! - Answers ARP requests and learns peer MACs automatically.
//! - Answers ICMP Echo Requests (`ping`).
//! - Implements a multi-connection passive TCP server wired directly into
//!   `crate::fs::socket::Socket`, so standard `socket`/`bind`/`listen`/`accept`/
//!   `read`/`write`/`close` syscalls serve real LAN/HTTP traffic.

pub mod packet;

use alloc::collections::VecDeque;
use alloc::format;
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;
use lazy_static::lazy_static;
use log::{info, warn};
use spin::Mutex;

use crate::drivers::net::axi_eth::{AxiEth, MAX_FRAME_LEN, RX_BUF_CAP};
use crate::fs::socket::{
    lookup_tcp_listener, new_accepted_tcp_socket_inner, SocketInner, SocketState,
};
use crate::sync::SpinLock;
use crate::task::{wakeup_task, TaskControlBlock};
use crate::timer::{get_time_ms, get_time_us};
use packet::{
    build_arp_frame, build_icmp_echo_reply, build_tcp_frame, format_ip, parse_arp, parse_eth,
    parse_ip, parse_ipv4, parse_tcp, tcp_checksum, ARP_OP_REPLY, ARP_OP_REQUEST, BROADCAST_MAC,
    ETH_TYPE_ARP, ETH_TYPE_IPV4, ICMP_ECHO_REQUEST, IP_PROTO_ICMP, IP_PROTO_TCP, TCP_ACK,
    TCP_FIN, TCP_MSS, TCP_PSH, TCP_RST, TCP_SYN,
};

/// Default static IPv4 address for direct laptop-to-FPGA Ethernet cable setup.
pub const DEFAULT_IP: [u8; 4] = [192, 168, 10, 2];
/// Default IPv4 subnet mask.
pub const DEFAULT_MASK: [u8; 4] = [255, 255, 255, 0];

const MAX_ARP_ENTRIES: usize = 8;
const MAX_TCP_CONNS: usize = 8;
const TCP_RX_BUF_CAP: usize = 65536;
const TCP_TX_BUF_CAP: usize = 65536;
const TCP_INITIAL_RTO_MS: usize = 250;
const TCP_MAX_RTO_MS: usize = 2000;
const TCP_MAX_RETRIES: u8 = 8;
const TCP_TIME_WAIT_MS: usize = 2000;
const MAX_RX_PER_POLL: usize = 16;

#[inline]
fn seq_le(a: u32, b: u32) -> bool {
    (a.wrapping_sub(b) as i32) <= 0
}

#[inline]
fn seq_gt(a: u32, b: u32) -> bool {
    (a.wrapping_sub(b) as i32) > 0
}

#[inline]
fn seq_ge(a: u32, b: u32) -> bool {
    (a.wrapping_sub(b) as i32) >= 0
}

#[derive(Clone, Copy)]
struct ArpEntry {
    ip: [u8; 4],
    mac: [u8; 6],
    last_seen_ms: usize,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum TcpState {
    SynReceived,
    Established,
    FinWait1,
    FinWait2,
    CloseWait,
    LastAck,
    Closing,
    TimeWait,
    Closed,
}

impl TcpState {
    fn as_str(self) -> &'static str {
        match self {
            TcpState::SynReceived => "SYN_RECV",
            TcpState::Established => "ESTABLISHED",
            TcpState::FinWait1 => "FIN_WAIT1",
            TcpState::FinWait2 => "FIN_WAIT2",
            TcpState::CloseWait => "CLOSE_WAIT",
            TcpState::LastAck => "LAST_ACK",
            TcpState::Closing => "CLOSING",
            TcpState::TimeWait => "TIME_WAIT",
            TcpState::Closed => "CLOSED",
        }
    }
}

struct TcpConn {
    id: usize,
    state: TcpState,
    local_port: u16,
    remote_ip: [u8; 4],
    remote_port: u16,
    remote_mac: [u8; 6],
    snd_una: u32,
    snd_nxt: u32,
    rcv_nxt: u32,
    remote_win: u16,
    remote_mss: u16,
    tx_buf: VecDeque<u8>,
    sent_offset: usize,
    fin_sent: bool,
    fin_acked: bool,
    fin_seq: Option<u32>,
    app_closed: bool,
    last_tx_ms: usize,
    rto_ms: usize,
    retries: u8,
    time_wait_until: usize,
    socket: Option<Arc<SpinLock<SocketInner>>>,
}

impl TcpConn {
    fn new_syn_recv(
        id: usize,
        local_port: u16,
        remote_ip: [u8; 4],
        remote_port: u16,
        remote_mac: [u8; 6],
        peer_seq: u32,
        peer_win: u16,
        peer_mss: u16,
        isn: u32,
        now_ms: usize,
    ) -> Self {
        Self {
            id,
            state: TcpState::SynReceived,
            local_port,
            remote_ip,
            remote_port,
            remote_mac,
            snd_una: isn,
            snd_nxt: isn.wrapping_add(1),
            rcv_nxt: peer_seq.wrapping_add(1),
            remote_win: peer_win.max(512),
            remote_mss: peer_mss.clamp(256, TCP_MSS as u16),
            tx_buf: VecDeque::new(),
            sent_offset: 0,
            fin_sent: false,
            fin_acked: false,
            fin_seq: None,
            app_closed: false,
            last_tx_ms: now_ms,
            rto_ms: TCP_INITIAL_RTO_MS,
            retries: 0,
            time_wait_until: 0,
            socket: None,
        }
    }

    fn advertised_window(&self) -> u16 {
        let used = self
            .socket
            .as_ref()
            .map(|sock| sock.lock().rx_buffer.len())
            .unwrap_or(0);
        TCP_RX_BUF_CAP.saturating_sub(used).min(u16::MAX as usize) as u16
    }

    fn match_tuple(&self, local_port: u16, remote_ip: [u8; 4], remote_port: u16) -> bool {
        self.state != TcpState::Closed
            && self.local_port == local_port
            && self.remote_ip == remote_ip
            && self.remote_port == remote_port
    }
}

struct NetStack {
    eth: Option<AxiEth>,
    mac: [u8; 6],
    local_ip: [u8; 4],
    netmask: [u8; 4],
    ip_id: u16,
    arp_cache: Vec<ArpEntry>,
    conns: Vec<Option<TcpConn>>,
    next_conn_id: usize,
}

impl NetStack {
    fn new() -> Self {
        let mut conns = Vec::with_capacity(MAX_TCP_CONNS);
        for _ in 0..MAX_TCP_CONNS {
            conns.push(None);
        }
        let (eth, mac) = match crate::board::axi_eth_config() {
            Some((base, fdt_mac)) => match AxiEth::probe_and_init(base, fdt_mac) {
                Ok(dev) => {
                    info!(
                        "[net] ready on eth0 IP={} mask={}",
                        format_ip(DEFAULT_IP),
                        format_ip(DEFAULT_MASK)
                    );
                    (Some(dev), fdt_mac)
                }
                Err(reason) => {
                    warn!("[net] AXI-ETH init failed ({}); networking disabled", reason);
                    (None, fdt_mac)
                }
            },
            None => (None, crate::board::DEFAULT_AXI_ETH_MAC),
        };
        Self {
            eth,
            mac,
            local_ip: DEFAULT_IP,
            netmask: DEFAULT_MASK,
            ip_id: 1,
            arp_cache: Vec::new(),
            conns,
            next_conn_id: 1,
        }
    }

    fn next_ip_id(&mut self) -> u16 {
        let id = self.ip_id;
        self.ip_id = self.ip_id.wrapping_add(1);
        id
    }

    fn learn_arp(&mut self, ip: [u8; 4], mac: [u8; 6], now_ms: usize) {
        if ip == [0, 0, 0, 0] || mac == [0; 6] {
            return;
        }
        if let Some(entry) = self.arp_cache.iter_mut().find(|e| e.ip == ip) {
            entry.mac = mac;
            entry.last_seen_ms = now_ms;
            return;
        }
        if self.arp_cache.len() >= MAX_ARP_ENTRIES {
            if let Some((oldest_idx, _)) = self
                .arp_cache
                .iter()
                .enumerate()
                .min_by_key(|(_, e)| e.last_seen_ms)
            {
                self.arp_cache.remove(oldest_idx);
            }
        }
        self.arp_cache.push(ArpEntry {
            ip,
            mac,
            last_seen_ms: now_ms,
        });
    }

    fn send_raw(&mut self, frame: &[u8]) {
        if let Some(eth) = self.eth.as_mut() {
            let _ = eth.send_frame(frame);
        }
    }

    fn send_tcp_packet(
        &mut self,
        dst_mac: [u8; 6],
        dst_ip: [u8; 4],
        src_port: u16,
        dst_port: u16,
        seq: u32,
        ack: u32,
        flags: u8,
        window: u16,
        include_mss: bool,
        payload: &[u8],
    ) {
        let mut buf = [0u8; MAX_FRAME_LEN];
        let ip_id = self.next_ip_id();
        if let Some(len) = build_tcp_frame(
            &mut buf,
            dst_mac,
            self.mac,
            self.local_ip,
            dst_ip,
            ip_id,
            src_port,
            dst_port,
            seq,
            ack,
            flags,
            window,
            include_mss,
            payload,
        ) {
            self.send_raw(&buf[..len]);
        }
    }

    fn find_slot_by_id(&self, conn_id: usize) -> Option<usize> {
        self.conns
            .iter()
            .position(|slot| matches!(slot, Some(c) if c.id == conn_id))
    }

    fn find_slot_by_tuple(
        &self,
        local_port: u16,
        remote_ip: [u8; 4],
        remote_port: u16,
    ) -> Option<usize> {
        self.conns.iter().position(|slot| {
            matches!(slot, Some(c) if c.match_tuple(local_port, remote_ip, remote_port))
        })
    }

    fn alloc_slot(&mut self) -> Option<usize> {
        if let Some(idx) = self.conns.iter().position(|s| s.is_none()) {
            return Some(idx);
        }
        // Reclaim oldest TIME_WAIT slot if all slots are occupied.
        let mut candidate: Option<(usize, usize)> = None;
        for (idx, slot) in self.conns.iter().enumerate() {
            if let Some(c) = slot {
                if c.state == TcpState::TimeWait {
                    if candidate.map_or(true, |(_, t)| c.time_wait_until < t) {
                        candidate = Some((idx, c.time_wait_until));
                    }
                }
            }
        }
        if let Some((idx, _)) = candidate {
            self.conns[idx] = None;
            return Some(idx);
        }
        None
    }

    fn flush_conn(&mut self, idx: usize, now_ms: usize, waiters: &mut Vec<Arc<TaskControlBlock>>) {
        loop {
            let pkt = {
                let Some(conn) = self.conns[idx].as_mut() else {
                    return;
                };
                if !matches!(
                    conn.state,
                    TcpState::Established | TcpState::CloseWait | TcpState::FinWait1 | TcpState::LastAck
                ) {
                    return;
                }
                if conn.sent_offset < conn.tx_buf.len()
                    && matches!(conn.state, TcpState::Established | TcpState::CloseWait)
                {
                    let inflight = conn.sent_offset;
                    let win_avail = (conn.remote_win as usize).saturating_sub(inflight);
                    if win_avail == 0 {
                        return;
                    }
                    let chunk_len = (conn.tx_buf.len() - conn.sent_offset)
                        .min(win_avail)
                        .min(conn.remote_mss as usize)
                        .min(TCP_MSS);
                    let mut payload = [0u8; TCP_MSS];
                    for (i, slot) in payload[..chunk_len].iter_mut().enumerate() {
                        *slot = conn.tx_buf[conn.sent_offset + i];
                    }
                    let seq = conn.snd_una.wrapping_add(conn.sent_offset as u32);
                    conn.sent_offset += chunk_len;
                    conn.snd_nxt = conn.snd_una.wrapping_add(conn.sent_offset as u32);
                    conn.last_tx_ms = now_ms;
                    let flags = if conn.sent_offset == conn.tx_buf.len() {
                        TCP_ACK | TCP_PSH
                    } else {
                        TCP_ACK
                    };
                    let win = conn.advertised_window();
                    (
                        conn.remote_mac,
                        conn.remote_ip,
                        conn.local_port,
                        conn.remote_port,
                        seq,
                        conn.rcv_nxt,
                        flags,
                        win,
                        payload,
                        chunk_len,
                    )
                } else if conn.app_closed && conn.tx_buf.is_empty() && !conn.fin_sent {
                    let seq = conn.snd_nxt;
                    conn.fin_sent = true;
                    conn.fin_seq = Some(seq);
                    conn.snd_nxt = seq.wrapping_add(1);
                    conn.last_tx_ms = now_ms;
                    conn.retries = 0;
                    conn.rto_ms = TCP_INITIAL_RTO_MS;
                    conn.state = match conn.state {
                        TcpState::Established => TcpState::FinWait1,
                        TcpState::CloseWait => TcpState::LastAck,
                        other => other,
                    };
                    let win = conn.advertised_window();
                    (
                        conn.remote_mac,
                        conn.remote_ip,
                        conn.local_port,
                        conn.remote_port,
                        seq,
                        conn.rcv_nxt,
                        TCP_ACK | TCP_FIN,
                        win,
                        [0u8; TCP_MSS],
                        0,
                    )
                } else {
                    break;
                }
            };
            self.send_tcp_packet(
                pkt.0,
                pkt.1,
                pkt.2,
                pkt.3,
                pkt.4,
                pkt.5,
                pkt.6,
                pkt.7,
                false,
                &pkt.8[..pkt.9],
            );
            if pkt.9 == 0 {
                break;
            }
        }
        if let Some(conn) = self.conns[idx].as_ref() {
            if conn.state == TcpState::Closed {
                if let Some(sock) = conn.socket.as_ref() {
                    let mut si = sock.lock();
                    si.state = SocketState::Disconnected;
                    waiters.extend(si.take_all_waiters());
                }
            }
        }
    }

    fn handle_arp(&mut self, data: &[u8], now_ms: usize) {
        let Some(arp) = parse_arp(data) else {
            return;
        };
        self.learn_arp(arp.spa, arp.sha, now_ms);
        if arp.op == ARP_OP_REQUEST && arp.tpa == self.local_ip {
            let mut reply = [0u8; 64];
            let len = build_arp_frame(
                &mut reply,
                arp.sha,
                self.mac,
                ARP_OP_REPLY,
                self.mac,
                self.local_ip,
                arp.sha,
                arp.spa,
            );
            self.send_raw(&reply[..len]);
        }
    }

    fn handle_icmp(&mut self, src_mac: [u8; 6], src_ip: [u8; 4], payload: &[u8]) {
        if payload.len() >= 8 && payload[0] == ICMP_ECHO_REQUEST && payload[1] == 0 {
            let mut buf = [0u8; MAX_FRAME_LEN];
            let ip_id = self.next_ip_id();
            if let Some(len) = build_icmp_echo_reply(
                &mut buf, src_mac, self.mac, self.local_ip, src_ip, ip_id, payload,
            ) {
                self.send_raw(&buf[..len]);
            }
        }
    }

    fn send_rst(
        &mut self,
        dst_mac: [u8; 6],
        dst_ip: [u8; 4],
        local_port: u16,
        remote_port: u16,
        seq: u32,
        ack: u32,
        has_ack: bool,
    ) {
        let flags = if has_ack { TCP_RST | TCP_ACK } else { TCP_RST };
        self.send_tcp_packet(
            dst_mac,
            dst_ip,
            local_port,
            remote_port,
            seq,
            ack,
            flags,
            0,
            false,
            &[],
        );
    }

    fn process_tcp_payload(
        &mut self,
        idx: usize,
        seg_seq: u32,
        seg_flags: u8,
        payload: &[u8],
        now_ms: usize,
        waiters: &mut Vec<Arc<TaskControlBlock>>,
    ) {
        let mut need_ack = false;
        let mut ack_pkt: Option<([u8; 6], [u8; 4], u16, u16, u32, u32, u16)> = None;

        if let Some(conn) = self.conns[idx].as_mut() {
            if !payload.is_empty() {
                let rcv_nxt = conn.rcv_nxt;
                let seg_end = seg_seq.wrapping_add(payload.len() as u32);
                if seq_le(seg_seq, rcv_nxt) && seq_gt(seg_end, rcv_nxt) {
                    let skip = rcv_nxt.wrapping_sub(seg_seq) as usize;
                    let fresh = &payload[skip..];
                    if let Some(sock) = conn.socket.as_ref() {
                        let mut si = sock.lock();
                        let avail = TCP_RX_BUF_CAP.saturating_sub(si.rx_buffer.len());
                        let take = fresh.len().min(avail);
                        if take > 0 {
                            si.rx_buffer.extend(fresh[..take].iter().copied());
                            conn.rcv_nxt = conn.rcv_nxt.wrapping_add(take as u32);
                            waiters.extend(si.take_read_ready_waiters());
                        }
                    }
                }
                need_ack = true;
            }

            if (seg_flags & TCP_FIN) != 0 {
                let fin_seq = seg_seq.wrapping_add(payload.len() as u32);
                if fin_seq == conn.rcv_nxt {
                    conn.rcv_nxt = conn.rcv_nxt.wrapping_add(1);
                    match conn.state {
                        TcpState::Established => conn.state = TcpState::CloseWait,
                        TcpState::FinWait1 => conn.state = TcpState::Closing,
                        TcpState::FinWait2 => {
                            conn.state = TcpState::TimeWait;
                            conn.time_wait_until = now_ms + TCP_TIME_WAIT_MS;
                        }
                        _ => {}
                    }
                    if let Some(sock) = conn.socket.as_ref() {
                        let mut si = sock.lock();
                        si.peer_closed = true;
                        waiters.extend(si.take_read_ready_waiters());
                    }
                }
                need_ack = true;
            }

            if need_ack {
                ack_pkt = Some((
                    conn.remote_mac,
                    conn.remote_ip,
                    conn.local_port,
                    conn.remote_port,
                    conn.snd_nxt,
                    conn.rcv_nxt,
                    conn.advertised_window(),
                ));
            }
        }

        if let Some((mac, ip, lp, rp, seq, ack, win)) = ack_pkt {
            self.send_tcp_packet(mac, ip, lp, rp, seq, ack, TCP_ACK, win, false, &[]);
        }
    }

    fn handle_tcp(
        &mut self,
        src_mac: [u8; 6],
        src_ip: [u8; 4],
        tcp_bytes: &[u8],
        now_ms: usize,
        waiters: &mut Vec<Arc<TaskControlBlock>>,
    ) {
        if tcp_checksum(src_ip, self.local_ip, tcp_bytes) != 0 {
            return;
        }
        let Some(seg) = parse_tcp(tcp_bytes) else {
            return;
        };

        let existing = self.find_slot_by_tuple(seg.dst_port, src_ip, seg.src_port);
        if let Some(idx) = existing {
            let state = self.conns[idx].as_ref().unwrap().state;
            let mut recycled_time_wait = false;
            if (seg.flags & TCP_RST) != 0 {
                if let Some(conn) = self.conns[idx].take() {
                    if let Some(sock) = conn.socket {
                        let mut si = sock.lock();
                        si.peer_closed = true;
                        si.state = SocketState::Disconnected;
                        waiters.extend(si.take_all_waiters());
                    }
                }
                return;
            }

            if (seg.flags & TCP_SYN) != 0 {
                if state == TcpState::SynReceived {
                    let pkt = {
                        let c = self.conns[idx].as_mut().unwrap();
                        c.last_tx_ms = now_ms;
                        (
                            c.remote_mac,
                            c.remote_ip,
                            c.local_port,
                            c.remote_port,
                            c.snd_una,
                            c.rcv_nxt,
                            c.advertised_window(),
                        )
                    };
                    self.send_tcp_packet(
                        pkt.0,
                        pkt.1,
                        pkt.2,
                        pkt.3,
                        pkt.4,
                        pkt.5,
                        TCP_SYN | TCP_ACK,
                        pkt.6,
                        true,
                        &[],
                    );
                    return;
                }
                if state == TcpState::TimeWait {
                    self.conns[idx] = None;
                    recycled_time_wait = true;
                } else {
                    return;
                }
            }
            if !recycled_time_wait {
                // Update window and handle ACK progression.
                let mut accepted_listener: Option<(Arc<SpinLock<SocketInner>>, Arc<SpinLock<SocketInner>>)> =
                    None;
                {
                    let conn = self.conns[idx].as_mut().unwrap();
                    conn.remote_mac = src_mac;
                    conn.remote_win = seg.window;

                    if (seg.flags & TCP_ACK) != 0 {
                        if conn.state == TcpState::SynReceived && seg.ack == conn.snd_nxt {
                            conn.snd_una = seg.ack;
                            conn.state = TcpState::Established;
                            conn.retries = 0;
                            conn.rto_ms = TCP_INITIAL_RTO_MS;
                            conn.last_tx_ms = now_ms;
                            if let Some(listener) = lookup_tcp_listener(conn.local_port) {
                                let accepted = new_accepted_tcp_socket_inner(
                                    conn.id,
                                    conn.local_port.to_be(),
                                    conn.remote_ip,
                                    conn.remote_port.to_be(),
                                );
                                conn.socket = Some(Arc::clone(&accepted));
                                accepted_listener = Some((listener, accepted));
                            } else {
                                let lp = conn.local_port;
                                let rp = conn.remote_port;
                                let ip = conn.remote_ip;
                                let mac = conn.remote_mac;
                                let seq = seg.ack;
                                self.conns[idx] = None;
                                self.send_rst(mac, ip, lp, rp, seq, 0, false);
                                return;
                            }
                        } else if conn.state != TcpState::SynReceived {
                            let data_end = conn.snd_una.wrapping_add(conn.sent_offset as u32);
                            if seq_gt(seg.ack, conn.snd_una) && seq_le(seg.ack, conn.snd_nxt) {
                                let data_ack = if seq_gt(seg.ack, data_end) {
                                    data_end
                                } else {
                                    seg.ack
                                };
                                let acked = data_ack.wrapping_sub(conn.snd_una) as usize;
                                if acked > 0 && acked <= conn.sent_offset {
                                    conn.tx_buf.drain(..acked);
                                    conn.sent_offset -= acked;
                                    conn.snd_una = conn.snd_una.wrapping_add(acked as u32);
                                    conn.retries = 0;
                                    conn.rto_ms = TCP_INITIAL_RTO_MS;
                                    conn.last_tx_ms = now_ms;
                                }
                                if let Some(fin_seq) = conn.fin_seq {
                                    if seq_ge(seg.ack, fin_seq.wrapping_add(1)) {
                                        conn.snd_una = fin_seq.wrapping_add(1);
                                        conn.fin_acked = true;
                                        conn.retries = 0;
                                        conn.rto_ms = TCP_INITIAL_RTO_MS;
                                        match conn.state {
                                            TcpState::FinWait1 => conn.state = TcpState::FinWait2,
                                            TcpState::Closing => {
                                                conn.state = TcpState::TimeWait;
                                                conn.time_wait_until = now_ms + TCP_TIME_WAIT_MS;
                                            }
                                            TcpState::LastAck => conn.state = TcpState::Closed,
                                            _ => {}
                                        }
                                    }
                                }
                            }
                        }
                    }
                }

                if let Some((listener, accepted)) = accepted_listener {
                    let mut li = listener.lock();
                    li.pending.push_back(accepted);
                    waiters.extend(li.take_accept_ready_waiters());
                }

                let cur_state = self.conns[idx].as_ref().map(|c| c.state);
                if matches!(
                    cur_state,
                    Some(
                        TcpState::Established
                            | TcpState::FinWait1
                            | TcpState::FinWait2
                            | TcpState::CloseWait
                    )
                ) {
                    self.process_tcp_payload(idx, seg.seq, seg.flags, seg.payload, now_ms, waiters);
                    self.flush_conn(idx, now_ms, waiters);
                }

                if matches!(self.conns[idx].as_ref().map(|c| c.state), Some(TcpState::Closed)) {
                    if let Some(conn) = self.conns[idx].take() {
                        if let Some(sock) = conn.socket {
                            let mut si = sock.lock();
                            si.state = SocketState::Disconnected;
                            waiters.extend(si.take_all_waiters());
                        }
                    }
                }
                return;
            }
        }

        // No existing connection for this 4-tuple.
        if (seg.flags & TCP_RST) != 0 {
            return;
        }
        if (seg.flags & TCP_SYN) != 0 && (seg.flags & TCP_ACK) == 0 {
            if lookup_tcp_listener(seg.dst_port).is_some() {
                if let Some(slot_idx) = self.alloc_slot() {
                    let conn_id = self.next_conn_id;
                    self.next_conn_id = self.next_conn_id.wrapping_add(1).max(1);
                    let isn = (get_time_us() as u32) ^ ((conn_id as u32).wrapping_mul(0x9e37_79b9));
                    let peer_mss = seg.mss.unwrap_or(536);
                    let conn = TcpConn::new_syn_recv(
                        conn_id,
                        seg.dst_port,
                        src_ip,
                        seg.src_port,
                        src_mac,
                        seg.seq,
                        seg.window,
                        peer_mss,
                        isn,
                        now_ms,
                    );
                    let ack = conn.rcv_nxt;
                    let win = conn.advertised_window();
                    self.conns[slot_idx] = Some(conn);
                    self.send_tcp_packet(
                        src_mac,
                        src_ip,
                        seg.dst_port,
                        seg.src_port,
                        isn,
                        ack,
                        TCP_SYN | TCP_ACK,
                        win,
                        true,
                        &[],
                    );
                }
                return;
            }
        }
        // Unmatched segment targeting a closed port: send RST so clients fail fast.
        if (seg.flags & TCP_ACK) != 0 {
            self.send_rst(src_mac, src_ip, seg.dst_port, seg.src_port, seg.ack, 0, false);
        } else {
            let ack = seg
                .seq
                .wrapping_add(seg.payload.len() as u32)
                .wrapping_add(if (seg.flags & TCP_SYN) != 0 { 1 } else { 0 })
                .wrapping_add(if (seg.flags & TCP_FIN) != 0 { 1 } else { 0 });
            self.send_rst(src_mac, src_ip, seg.dst_port, seg.src_port, 0, ack, true);
        }
    }

    fn handle_frame(&mut self, frame: &[u8], now_ms: usize, waiters: &mut Vec<Arc<TaskControlBlock>>) {
        let Some(eth) = parse_eth(frame) else {
            return;
        };
        if eth.dst != self.mac && eth.dst != BROADCAST_MAC {
            return;
        }
        match eth.ethertype {
            ETH_TYPE_ARP => self.handle_arp(eth.payload, now_ms),
            ETH_TYPE_IPV4 => {
                let Some(ip) = parse_ipv4(eth.payload) else {
                    return;
                };
                if ip.dst != self.local_ip {
                    return;
                }
                self.learn_arp(ip.src, eth.src, now_ms);
                match ip.proto {
                    IP_PROTO_ICMP => self.handle_icmp(eth.src, ip.src, ip.payload),
                    IP_PROTO_TCP => self.handle_tcp(eth.src, ip.src, ip.payload, now_ms, waiters),
                    _ => {}
                }
            }
            _ => {}
        }
    }

    fn tick_timers(&mut self, now_ms: usize, waiters: &mut Vec<Arc<TaskControlBlock>>) {
        for idx in 0..self.conns.len() {
            let mut action = 0u8; // 0=none, 1=synack, 2=data, 3=fin, 4=rst_close, 5=close
            let mut tx_args = ([0u8; 6], [0u8; 4], 0u16, 0u16, 0u32, 0u32, 0u8, 0u16);
            let mut data_buf = [0u8; TCP_MSS];
            let mut data_len = 0usize;
            if let Some(conn) = self.conns[idx].as_mut() {
                match conn.state {
                    TcpState::Closed => action = 5,
                    TcpState::TimeWait => {
                        if now_ms >= conn.time_wait_until {
                            action = 5;
                        }
                    }
                    TcpState::SynReceived => {
                        if now_ms.saturating_sub(conn.last_tx_ms) >= conn.rto_ms {
                            if conn.retries >= 6 {
                                action = 5;
                            } else {
                                conn.retries += 1;
                                conn.rto_ms = (conn.rto_ms * 2).min(TCP_MAX_RTO_MS);
                                conn.last_tx_ms = now_ms;
                                tx_args = (
                                    conn.remote_mac,
                                    conn.remote_ip,
                                    conn.local_port,
                                    conn.remote_port,
                                    conn.snd_una,
                                    conn.rcv_nxt,
                                    TCP_SYN | TCP_ACK,
                                    conn.advertised_window(),
                                );
                                action = 1;
                            }
                        }
                    }
                    TcpState::Established
                    | TcpState::CloseWait
                    | TcpState::FinWait1
                    | TcpState::LastAck
                    | TcpState::Closing => {
                        if conn.sent_offset > 0
                            && now_ms.saturating_sub(conn.last_tx_ms) >= conn.rto_ms
                        {
                            if conn.retries >= TCP_MAX_RETRIES {
                                tx_args = (
                                    conn.remote_mac,
                                    conn.remote_ip,
                                    conn.local_port,
                                    conn.remote_port,
                                    conn.snd_una,
                                    conn.rcv_nxt,
                                    TCP_RST | TCP_ACK,
                                    0,
                                );
                                action = 4;
                            } else {
                                conn.retries += 1;
                                conn.rto_ms = (conn.rto_ms * 2).min(TCP_MAX_RTO_MS);
                                conn.last_tx_ms = now_ms;
                                data_len = conn
                                    .sent_offset
                                    .min(conn.remote_mss as usize)
                                    .min(TCP_MSS);
                                for (i, slot) in data_buf[..data_len].iter_mut().enumerate() {
                                    *slot = conn.tx_buf[i];
                                }
                                tx_args = (
                                    conn.remote_mac,
                                    conn.remote_ip,
                                    conn.local_port,
                                    conn.remote_port,
                                    conn.snd_una,
                                    conn.rcv_nxt,
                                    TCP_ACK | TCP_PSH,
                                    conn.advertised_window(),
                                );
                                action = 2;
                            }
                        } else if conn.fin_sent
                            && !conn.fin_acked
                            && conn.tx_buf.is_empty()
                            && now_ms.saturating_sub(conn.last_tx_ms) >= conn.rto_ms
                        {
                            if conn.retries >= TCP_MAX_RETRIES {
                                action = 5;
                            } else if let Some(fs) = conn.fin_seq {
                                conn.retries += 1;
                                conn.rto_ms = (conn.rto_ms * 2).min(TCP_MAX_RTO_MS);
                                conn.last_tx_ms = now_ms;
                                tx_args = (
                                    conn.remote_mac,
                                    conn.remote_ip,
                                    conn.local_port,
                                    conn.remote_port,
                                    fs,
                                    conn.rcv_nxt,
                                    TCP_ACK | TCP_FIN,
                                    conn.advertised_window(),
                                );
                                action = 3;
                            }
                        }
                    }
                    TcpState::FinWait2 => {
                        // Guard against silent peers abandoning half-closed sockets.
                        if conn.app_closed && now_ms.saturating_sub(conn.last_tx_ms) >= 15_000 {
                            action = 5;
                        }
                    }
                }
            }
            match action {
                1 => self.send_tcp_packet(
                    tx_args.0, tx_args.1, tx_args.2, tx_args.3, tx_args.4, tx_args.5, tx_args.6,
                    tx_args.7, true, &[],
                ),
                2 => self.send_tcp_packet(
                    tx_args.0,
                    tx_args.1,
                    tx_args.2,
                    tx_args.3,
                    tx_args.4,
                    tx_args.5,
                    tx_args.6,
                    tx_args.7,
                    false,
                    &data_buf[..data_len],
                ),
                3 => self.send_tcp_packet(
                    tx_args.0, tx_args.1, tx_args.2, tx_args.3, tx_args.4, tx_args.5, tx_args.6,
                    tx_args.7, false, &[],
                ),
                4 => {
                    self.send_tcp_packet(
                        tx_args.0, tx_args.1, tx_args.2, tx_args.3, tx_args.4, tx_args.5,
                        tx_args.6, 0, false, &[],
                    );
                    if let Some(conn) = self.conns[idx].take() {
                        if let Some(sock) = conn.socket {
                            let mut si = sock.lock();
                            si.peer_closed = true;
                            si.state = SocketState::Disconnected;
                            waiters.extend(si.take_all_waiters());
                        }
                    }
                }
                5 => {
                    if let Some(conn) = self.conns[idx].take() {
                        if let Some(sock) = conn.socket {
                            let mut si = sock.lock();
                            si.state = SocketState::Disconnected;
                            waiters.extend(si.take_all_waiters());
                        }
                    }
                }
                _ => {}
            }
        }
    }

    fn poll_inner(&mut self) -> Vec<Arc<TaskControlBlock>> {
        let mut waiters = Vec::new();
        if self.eth.is_none() {
            return waiters;
        }
        let now_ms = get_time_ms();
        let mut frame = [0u8; RX_BUF_CAP];
        for _ in 0..MAX_RX_PER_POLL {
            let rx_len = match self.eth.as_mut() {
                Some(eth) => eth.pop_rx(&mut frame),
                None => None,
            };
            let Some(len) = rx_len else {
                break;
            };
            self.handle_frame(&frame[..len], now_ms, &mut waiters);
        }
        // Flush any queued TX data across active connections before ticking timers.
        for idx in 0..self.conns.len() {
            if self.conns[idx].is_some() {
                self.flush_conn(idx, now_ms, &mut waiters);
            }
        }
        self.tick_timers(now_ms, &mut waiters);
        waiters
    }

    fn format_status(&self) -> String {
        let mut out = String::new();
        out.push_str(&format!(
            "iface: eth0\nmac: {:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x}\nip: {}\nmask: {}\n",
            self.mac[0],
            self.mac[1],
            self.mac[2],
            self.mac[3],
            self.mac[4],
            self.mac[5],
            format_ip(self.local_ip),
            format_ip(self.netmask),
        ));
        if let Some(eth) = self.eth.as_ref() {
            let st = eth.status();
            out.push_str(&format!(
                "driver: axi-eth base={:#x} ring={} dma={}b nic_status={:#x}\n",
                st.base, st.ring_size, st.dma_addr_bits, st.nic_status
            ));
            out.push_str(&format!(
                "phy: addr={:?} id={:#06x}:{:#06x} link={} speed={}M duplex={}\n",
                st.phy_addr,
                st.phy_id.0,
                st.phy_id.1,
                if st.link_up { "UP" } else { "DOWN" },
                st.speed_mbps,
                if st.full_duplex { "full" } else { "half" },
            ));
            out.push_str(&format!(
                "rx: packets={} bytes={} errors={}\ntx: packets={} bytes={} drops={}\n",
                st.rx_packets, st.rx_bytes, st.rx_errors, st.tx_packets, st.tx_bytes, st.tx_drops
            ));
        } else {
            out.push_str("driver: unavailable (no riscv,axi-ethernet-1.0 in FDT or init failed)\n");
        }
        let active_conns = self.conns.iter().filter(|c| c.is_some()).count();
        out.push_str(&format!("tcp_conns: {}/{}\n", active_conns, MAX_TCP_CONNS));
        for conn in self.conns.iter().flatten() {
            out.push_str(&format!(
                "  #{}: {}:{} <- {}:{} state={} tx_q={} sent={}\n",
                conn.id,
                format_ip(self.local_ip),
                conn.local_port,
                format_ip(conn.remote_ip),
                conn.remote_port,
                conn.state.as_str(),
                conn.tx_buf.len(),
                conn.sent_offset
            ));
        }
        if !self.arp_cache.is_empty() {
            out.push_str("arp:\n");
            for entry in &self.arp_cache {
                out.push_str(&format!(
                    "  {} -> {:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x}\n",
                    format_ip(entry.ip),
                    entry.mac[0],
                    entry.mac[1],
                    entry.mac[2],
                    entry.mac[3],
                    entry.mac[4],
                    entry.mac[5],
                ));
            }
        }
        out
    }

    fn apply_ctl(&mut self, cmd: &str) -> Result<(), &'static str> {
        let mut parts = cmd.trim().split_whitespace();
        let Some(verb) = parts.next() else {
            return Ok(());
        };
        match verb {
            "ip" => {
                let raw = parts.next().ok_or("missing IPv4 address")?;
                let ip = parse_ip(raw).ok_or("invalid IPv4 address")?;
                self.local_ip = ip;
                info!("[net] local IP set to {}", format_ip(ip));
                Ok(())
            }
            "mask" => {
                let raw = parts.next().ok_or("missing netmask")?;
                let mask = parse_ip(raw).ok_or("invalid netmask")?;
                self.netmask = mask;
                Ok(())
            }
            "poll" => {
                let _ = self.poll_inner();
                Ok(())
            }
            "reset" => {
                if let Some(eth) = self.eth.as_mut() {
                    eth.reset_link();
                }
                Ok(())
            }
            _ => Err("unknown netctl command (use: ip/mask/poll/reset)"),
        }
    }
}

lazy_static! {
    static ref NET_STACK: Mutex<NetStack> = Mutex::new(NetStack::new());
}

fn wake_all(waiters: Vec<Arc<TaskControlBlock>>) {
    for task in waiters {
        wakeup_task(task);
    }
}

/// Eagerly probe `eth0@60020000` during kernel boot so link status prints on console.
pub fn init() {
    let _guard = NET_STACK.lock();
}

/// Return the active local IPv4 address configured on `eth0`.
pub fn local_ip() -> [u8; 4] {
    NET_STACK.lock().local_ip
}

/// Poll RX/TX rings and timers (blocking on the stack mutex).
pub fn poll() {
    let waiters = NET_STACK.lock().poll_inner();
    wake_all(waiters);
}

/// Poll RX/TX rings and timers without blocking (safe inside timer interrupt).
pub fn poll_nonblocking() {
    let waiters = match NET_STACK.try_lock() {
        Some(mut stack) => stack.poll_inner(),
        None => return,
    };
    wake_all(waiters);
}

/// Queue bytes onto a kernel TCP connection, returning how many bytes were accepted.
///
/// Returns `Ok(0)` if the peer TX buffer is temporarily full, or `Err(())` if closed.
pub fn tcp_queue_send(conn_id: usize, data: &[u8]) -> Result<usize, ()> {
    let (res, waiters) = {
        let mut stack = NET_STACK.lock();
        let mut waiters = stack.poll_inner();
        let Some(idx) = stack.find_slot_by_id(conn_id) else {
            drop(stack);
            wake_all(waiters);
            return Err(());
        };
        let state = stack.conns[idx].as_ref().unwrap().state;
        if !matches!(state, TcpState::Established | TcpState::CloseWait) {
            drop(stack);
            wake_all(waiters);
            return Err(());
        }
        let wrote = {
            let conn = stack.conns[idx].as_mut().unwrap();
            let avail = TCP_TX_BUF_CAP.saturating_sub(conn.tx_buf.len());
            let take = data.len().min(avail);
            if take > 0 {
                conn.tx_buf.extend(data[..take].iter().copied());
            }
            take
        };
        let now_ms = get_time_ms();
        stack.flush_conn(idx, now_ms, &mut waiters);
        (Ok(wrote), waiters)
    };
    wake_all(waiters);
    res
}

/// Mark a kernel TCP connection as closed by the application; FIN is sent after TX drains.
pub fn tcp_close(conn_id: usize) {
    let waiters = {
        let mut stack = NET_STACK.lock();
        let mut waiters = stack.poll_inner();
        if let Some(idx) = stack.find_slot_by_id(conn_id) {
            if let Some(conn) = stack.conns[idx].as_mut() {
                conn.app_closed = true;
                conn.socket = None;
            }
            let now_ms = get_time_ms();
            stack.flush_conn(idx, now_ms, &mut waiters);
        }
        waiters
    };
    wake_all(waiters);
}

/// Read human-readable network interface, PHY, ARP, and TCP status for `/dev/netctl`.
pub fn format_status_text() -> String {
    let mut stack = NET_STACK.lock();
    let waiters = stack.poll_inner();
    let text = stack.format_status();
    drop(stack);
    wake_all(waiters);
    text
}

/// Apply a line command written to `/dev/netctl`.
pub fn apply_control_command(cmd: &str) -> Result<(), &'static str> {
    let mut stack = NET_STACK.lock();
    let res = stack.apply_ctl(cmd);
    let waiters = stack.poll_inner();
    drop(stack);
    wake_all(waiters);
    res
}
