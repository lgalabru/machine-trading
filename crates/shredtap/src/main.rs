//! `mtx-shredtap`: when transactions become readable from the shreds
//! arriving at a validator's TVU port.
//!
//! ```text
//! mtx-shredtap measure --interface I --port P --seconds S --program B58... --out OUT.tsv
//! mtx-shredtap dump    --interface I --port P --seconds S --out SHREDS.bin
//! mtx-shredtap replay  --input SHREDS.bin --program B58... --out OUT.tsv
//! ```
//!
//! `measure` analyses live; `dump` saves raw datagrams with their kernel
//! arrival times so `replay` can analyse them again, anywhere, without
//! privileges. Capturing is Linux only and needs `CAP_NET_RAW`.

use std::io::{Read, Write};

use mtx_shredtap::{assemble::Assembler, recover::Recovery, scan, shred};

fn main() {
    if let Err(error) = run(std::env::args().skip(1).collect()) {
        eprintln!("mtx-shredtap: {error}");
        std::process::exit(1);
    }
}

/// Seconds a live analysis may run at most: minutes of mainnet traffic, so
/// a forgotten capture can't run for ever.
const SECONDS_MAX: u64 = 900;
/// Seconds a dump may run at most: about 4,400 datagrams a second of about
/// 1.2 KB is some 5 MB a second, so two minutes stay well under a gigabyte.
const DUMP_SECONDS_MAX: u64 = 120;
/// Bytes a dump writes at most, whatever the traffic.
const DUMP_BYTES_MAX: u64 = 2 << 30;
/// Programs a selection may name at most.
const PROGRAMS_MAX: usize = 16;
/// Shreds each side of an arriving one that an early search joins: a
/// transaction is at most a 4 KB v1, about 4 shreds of data.
const WINDOW_SHREDS: u32 = 4;
/// A dump record's header: arrival nanoseconds (8) and payload length (2).
const RECORD_HEADER_BYTES: usize = 10;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mode {
    Measure,
    Dump,
    Replay,
}

struct Args {
    mode: Mode,
    interface: String,
    port: u16,
    seconds: u64,
    programs: Vec<[u8; 32]>,
    input: String,
    out: String,
    /// Where to write the transactions found inside single shreds, if asked.
    early: String,
}

const USAGE: &str = "usage: mtx-shredtap measure|dump|replay (see the source's header)";

fn parse_args(args: &[String]) -> Result<Args, String> {
    let mut it = args.iter();
    let mode = match it.next().map(String::as_str) {
        Some("measure") => Mode::Measure,
        Some("dump") => Mode::Dump,
        Some("replay") => Mode::Replay,
        _ => return Err(USAGE.into()),
    };
    let mut parsed = Args {
        mode,
        interface: String::new(),
        port: 0,
        seconds: 0,
        programs: Vec::new(),
        input: String::new(),
        out: String::new(),
        early: String::new(),
    };
    while let Some(flag) = it.next() {
        let value = it.next().ok_or(format!("{flag} needs a value"))?;
        match flag.as_str() {
            "--interface" => parsed.interface = value.clone(),
            "--port" => parsed.port = value.parse::<u16>().map_err(|e| e.to_string())?,
            "--seconds" => parsed.seconds = value.parse::<u64>().map_err(|e| e.to_string())?,
            "--program" => parsed.programs.push(base58_32(value)?),
            "--input" => parsed.input = value.clone(),
            "--out" => parsed.out = value.clone(),
            "--early" => parsed.early = value.clone(),
            other => return Err(format!("unknown flag {other}")),
        }
    }
    if parsed.out.is_empty() {
        return Err("--out is required".into());
    }
    if mode != Mode::Dump && (parsed.programs.is_empty() || parsed.programs.len() > PROGRAMS_MAX) {
        return Err(format!("--program: 1 to {PROGRAMS_MAX}"));
    }
    if mode == Mode::Replay {
        if parsed.input.is_empty() {
            return Err("--input is required".into());
        }
        return Ok(parsed);
    }
    let seconds_max = if mode == Mode::Dump {
        DUMP_SECONDS_MAX
    } else {
        SECONDS_MAX
    };
    if parsed.seconds == 0 || parsed.seconds > seconds_max {
        return Err(format!("--seconds: 1 to {seconds_max}"));
    }
    if parsed.interface.is_empty() || parsed.port == 0 {
        return Err("--interface and --port are required".into());
    }
    Ok(parsed)
}

/// A 32-byte key from base58: a few lines instead of a dependency.
fn base58_32(text: &str) -> Result<[u8; 32], String> {
    const ALPHABET: &[u8] = b"123456789ABCDEFGHJKLMNPQRSTUVWXYZabcdefghijkmnopqrstuvwxyz";
    if text.len() > 44 {
        return Err(format!("{text}: not a 32-byte key"));
    }
    let mut bytes = [0u8; 32];
    for c in text.bytes() {
        let mut carry = ALPHABET
            .iter()
            .position(|a| *a == c)
            .ok_or(format!("{text}: not base58"))? as u32;
        for byte in bytes.iter_mut().rev() {
            carry += u32::from(*byte) * 58;
            *byte = (carry & 0xFF) as u8;
            carry >>= 8;
        }
        if carry != 0 {
            return Err(format!("{text}: longer than 32 bytes"));
        }
    }
    Ok(bytes)
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Datagrams in, the selected transactions' timings out, and the counts
/// that say where a capture's transactions went.
struct Analysis<W: Write> {
    /// Single-shred finds: the watched programs, the output, and the
    /// signatures already written (cleared past a bound: a repeat is harmless).
    early: Option<(scan::Keys, W, std::collections::HashSet<[u8; 64]>)>,
    recovery: Recovery,
    assembler: Assembler,
    programs: Vec<[u8; 32]>,
    out: W,
    packets: u64,
    data_shreds: u64,
    written: u64,
}

impl<W: Write> Analysis<W> {
    fn new(programs: Vec<[u8; 32]>, mut out: W, early: Option<W>) -> Result<Self, String> {
        let early = match early {
            Some(mut early) => {
                writeln!(early, "signature\tslot\tfound_ns").map_err(|e| e.to_string())?;
                Some((
                    scan::Keys::new(&programs),
                    early,
                    std::collections::HashSet::new(),
                ))
            }
            None => None,
        };
        writeln!(
            out,
            "signature\tslot\treadable_ns\tset_complete_ns\tslot_first_ns\tuses_lookup_tables"
        )
        .map_err(|e| e.to_string())?;
        Ok(Self {
            early,
            recovery: Recovery::default(),
            assembler: Assembler::default(),
            programs,
            out,
            packets: 0,
            data_shreds: 0,
            written: 0,
        })
    }

    fn datagram(&mut self, payload: &[u8], arrived_ns: u64) -> Result<(), String> {
        self.packets += 1;
        // A data shred as it came, then any its batch's parity let us rebuild.
        let rebuilt = self.recovery.push(payload);
        let as_came = shred::parse(payload).is_ok().then(|| payload.to_vec());
        for packet in as_came.into_iter().chain(rebuilt) {
            let Ok(parsed) = shred::parse(&packet) else {
                continue;
            };
            self.data_shreds += 1;
            let data = &packet[parsed.data_start..parsed.data_end];
            let decoded_now = self.assembler.push(parsed, data, arrived_ns);
            if let Some(window) = self
                .assembler
                .window(parsed.slot, parsed.index, WINDOW_SHREDS)
            {
                self.find_early(&window, parsed.slot, arrived_ns)?;
            }
            for decoded in decoded_now {
                let calls = |key: &[u8; 32]| self.programs.contains(key);
                if !decoded.transaction.keys.iter().any(calls) {
                    continue;
                }
                self.written += 1;
                writeln!(
                    self.out,
                    "{}\t{}\t{}\t{}\t{}\t{}",
                    hex(&decoded.transaction.signature),
                    decoded.slot,
                    decoded.readable_ns,
                    decoded.set_complete_ns,
                    decoded.slot_first_ns,
                    decoded.transaction.uses_lookup_tables
                )
                .map_err(|e| e.to_string())?;
            }
        }
        Ok(())
    }

    /// Transactions whole inside the arrived shreds around one that just
    /// came, as it comes.
    fn find_early(&mut self, data: &[u8], slot: u64, arrived_ns: u64) -> Result<(), String> {
        /// Signatures remembered before the set is cleared: minutes of DEX
        /// transactions.
        const SEEN_MAX: usize = 1 << 20;
        let Some((keys, out, seen)) = self.early.as_mut() else {
            return Ok(());
        };
        for hit in keys.hits(data) {
            for transaction in scan::locate(data, hit) {
                if seen.len() == SEEN_MAX {
                    seen.clear();
                }
                if seen.insert(transaction.signature) {
                    writeln!(
                        out,
                        "{}\t{}\t{}",
                        hex(&transaction.signature),
                        slot,
                        arrived_ns
                    )
                    .map_err(|e| e.to_string())?;
                }
            }
        }
        Ok(())
    }

    fn finish(mut self) -> Result<(), String> {
        self.out.flush().map_err(|e| e.to_string())?;
        if let Some((_, early, seen)) = self.early.as_mut() {
            early.flush().map_err(|e| e.to_string())?;
            eprintln!("found inside single shreds: {}", seen.len());
        }
        let a = &self.assembler;
        eprintln!(
            "packets {}, data shreds {} ({} rebuilt, {} rebuilds failed, {} rebuilt inconsistent), sets complete {}, sets malformed {}, transactions decoded {}, written {}",
            self.packets,
            self.data_shreds,
            self.recovery.rebuilt,
            self.recovery.failed,
            self.recovery.inconsistent,
            a.sets_complete,
            a.malformed,
            a.transactions,
            self.written
        );
        Ok(())
    }
}

fn run(args: Vec<String>) -> Result<(), String> {
    let args = parse_args(&args)?;
    let create = |path: &str| -> Result<std::io::BufWriter<std::fs::File>, String> {
        Ok(std::io::BufWriter::new(
            std::fs::File::create(path).map_err(|e| format!("{path}: {e}"))?,
        ))
    };
    let early = if args.early.is_empty() {
        None
    } else {
        Some(create(&args.early)?)
    };
    match args.mode {
        Mode::Replay => replay(
            &args.input,
            Analysis::new(args.programs.clone(), create(&args.out)?, early)?,
        ),
        Mode::Measure => {
            let mut analysis = Analysis::new(args.programs.clone(), create(&args.out)?, early)?;
            capture_for(&args, |payload, at| analysis.datagram(payload, at))?;
            analysis.finish()
        }
        Mode::Dump => {
            let mut out = create(&args.out)?;
            let mut written = 0u64;
            capture_for(&args, |payload, at| {
                let bytes = (RECORD_HEADER_BYTES + payload.len()) as u64;
                if written + bytes > DUMP_BYTES_MAX {
                    return Ok(());
                }
                written += bytes;
                out.write_all(&at.to_le_bytes())
                    .map_err(|e| e.to_string())?;
                out.write_all(&(payload.len() as u16).to_le_bytes())
                    .map_err(|e| e.to_string())?;
                out.write_all(payload).map_err(|e| e.to_string())
            })?;
            out.flush().map_err(|e| e.to_string())?;
            eprintln!("dumped {written} bytes");
            Ok(())
        }
    }
}

/// Analyse a dump: its records in order, each as it arrived.
fn replay<W: Write>(input: &str, mut analysis: Analysis<W>) -> Result<(), String> {
    let mut reader =
        std::io::BufReader::new(std::fs::File::open(input).map_err(|e| format!("{input}: {e}"))?);
    let mut header = [0u8; RECORD_HEADER_BYTES];
    let mut payload = vec![0u8; shred::SHRED_BYTES_MAX];
    loop {
        match reader.read_exact(&mut header) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => break,
            Err(e) => return Err(e.to_string()),
        }
        let at = u64::from_le_bytes(header[..8].try_into().expect("8 bytes"));
        let len = usize::from(u16::from_le_bytes([header[8], header[9]]));
        let payload = payload
            .get_mut(..len)
            .ok_or("a record longer than a packet")?;
        reader.read_exact(payload).map_err(|e| e.to_string())?;
        analysis.datagram(payload, at)?;
    }
    analysis.finish()
}

#[cfg(not(target_os = "linux"))]
fn capture_for(
    args: &Args,
    _each: impl FnMut(&[u8], u64) -> Result<(), String>,
) -> Result<(), String> {
    Err(format!(
        "capturing {}:{} for {} s needs Linux",
        args.interface, args.port, args.seconds
    ))
}

#[cfg(target_os = "linux")]
fn capture_for(
    args: &Args,
    mut each: impl FnMut(&[u8], u64) -> Result<(), String>,
) -> Result<(), String> {
    let socket = capture::Socket::open(&args.interface, args.port)?;
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(args.seconds);
    let mut buffer = [0u8; 2048];
    while std::time::Instant::now() < deadline {
        if let Some((payload, arrived_ns)) = socket.receive(&mut buffer)? {
            each(payload, arrived_ns)?;
        }
    }
    let (seen, dropped) = socket.statistics()?;
    eprintln!("kernel: {seen} packets queued to the socket, {dropped} dropped for lack of room");
    Ok(())
}

#[cfg(target_os = "linux")]
mod capture {
    //! A packet socket on one interface, filtered in the kernel to IPv4 UDP
    //! datagrams to one port, with the kernel's arrival time of each.

    use std::mem::{size_of, zeroed};

    /// A socket buffer large enough for a burst of a slot's shreds while
    /// the reader is busy: the kernel caps it at `net.core.rmem_max`.
    const RECEIVE_BUFFER_BYTES: libc::c_int = 64 << 20;
    /// How long a receive waits before the caller checks its deadline.
    const RECEIVE_WAIT_MS: libc::suseconds_t = 100;

    pub struct Socket {
        fd: libc::c_int,
    }

    impl Drop for Socket {
        fn drop(&mut self) {
            // SAFETY: `fd` is a socket this struct opened and owns.
            unsafe { libc::close(self.fd) };
        }
    }

    fn os_error(what: &str) -> String {
        format!("{what}: {}", std::io::Error::last_os_error())
    }

    impl Socket {
        pub fn open(interface: &str, port: u16) -> Result<Self, String> {
            let name = std::ffi::CString::new(interface).map_err(|e| e.to_string())?;
            // SAFETY: plain libc calls on values this function owns; each
            // result is checked before use.
            unsafe {
                let ifindex = libc::if_nametoindex(name.as_ptr());
                if ifindex == 0 {
                    return Err(os_error(interface));
                }
                let protocol = (libc::ETH_P_IP as u16).to_be();
                let fd = libc::socket(
                    libc::AF_PACKET,
                    libc::SOCK_DGRAM,
                    libc::c_int::from(protocol),
                );
                if fd < 0 {
                    return Err(os_error("packet socket (needs CAP_NET_RAW)"));
                }
                let socket = Socket { fd };
                // The filter first, so nothing else is queued before it holds.
                let mut program = filter(port);
                let fprog = libc::sock_fprog {
                    len: program.len() as u16,
                    filter: program.as_mut_ptr(),
                };
                socket.option(libc::SOL_SOCKET, libc::SO_ATTACH_FILTER, &fprog)?;
                socket.option(libc::SOL_SOCKET, libc::SO_RCVBUF, &RECEIVE_BUFFER_BYTES)?;
                socket.option(libc::SOL_SOCKET, libc::SO_TIMESTAMPNS, &1 as &libc::c_int)?;
                let wait = libc::timeval {
                    tv_sec: 0,
                    tv_usec: RECEIVE_WAIT_MS * 1_000,
                };
                socket.option(libc::SOL_SOCKET, libc::SO_RCVTIMEO, &wait)?;
                let mut address: libc::sockaddr_ll = zeroed();
                address.sll_family = libc::AF_PACKET as u16;
                address.sll_protocol = protocol;
                address.sll_ifindex = ifindex as i32;
                if libc::bind(
                    fd,
                    (&address as *const libc::sockaddr_ll).cast(),
                    size_of::<libc::sockaddr_ll>() as u32,
                ) < 0
                {
                    return Err(os_error("bind"));
                }
                Ok(socket)
            }
        }

        /// Packets the kernel queued and dropped since the last call.
        pub fn statistics(&self) -> Result<(u32, u32), String> {
            // SAFETY: `stats` is a live value of the size passed.
            unsafe {
                let mut stats: libc::tpacket_stats = zeroed();
                let mut len = size_of::<libc::tpacket_stats>() as libc::socklen_t;
                let got = libc::getsockopt(
                    self.fd,
                    libc::SOL_PACKET,
                    libc::PACKET_STATISTICS,
                    (&mut stats as *mut libc::tpacket_stats).cast(),
                    &mut len,
                );
                if got < 0 {
                    return Err(os_error("packet statistics"));
                }
                Ok((stats.tp_packets, stats.tp_drops))
            }
        }

        fn option<T>(
            &self,
            level: libc::c_int,
            name: libc::c_int,
            value: &T,
        ) -> Result<(), String> {
            // SAFETY: `value` is a live reference of the size passed.
            let set = unsafe {
                libc::setsockopt(
                    self.fd,
                    level,
                    name,
                    (value as *const T).cast(),
                    size_of::<T>() as u32,
                )
            };
            if set < 0 {
                Err(os_error("setsockopt"))
            } else {
                Ok(())
            }
        }

        /// The next incoming datagram's UDP payload and its arrival time in
        /// nanoseconds since the epoch; `None` after a wait with none, or for
        /// a packet this host sent.
        pub fn receive<'b>(&self, buffer: &'b mut [u8]) -> Result<Option<(&'b [u8], u64)>, String> {
            // SAFETY: the message header points at buffers alive for the
            // call; the control messages are read within `control`'s length.
            unsafe {
                let mut address: libc::sockaddr_ll = zeroed();
                let mut control = [0u8; 64];
                let mut io = libc::iovec {
                    iov_base: buffer.as_mut_ptr().cast(),
                    iov_len: buffer.len(),
                };
                let mut message: libc::msghdr = zeroed();
                message.msg_name = (&mut address as *mut libc::sockaddr_ll).cast();
                message.msg_namelen = size_of::<libc::sockaddr_ll>() as u32;
                message.msg_iov = &mut io;
                message.msg_iovlen = 1;
                message.msg_control = control.as_mut_ptr().cast();
                message.msg_controllen = control.len() as _;
                let received = libc::recvmsg(self.fd, &mut message, 0);
                if received < 0 {
                    let error = std::io::Error::last_os_error();
                    return match error.raw_os_error() {
                        Some(libc::EAGAIN) | Some(libc::EINTR) => Ok(None),
                        _ => Err(format!("recvmsg: {error}")),
                    };
                }
                if address.sll_pkttype == libc::PACKET_OUTGOING {
                    return Ok(None);
                }
                let mut arrived_ns = None;
                let mut header = libc::CMSG_FIRSTHDR(&message);
                while !header.is_null() {
                    if (*header).cmsg_level == libc::SOL_SOCKET
                        && (*header).cmsg_type == libc::SCM_TIMESTAMPNS
                    {
                        let at: libc::timespec =
                            std::ptr::read_unaligned(libc::CMSG_DATA(header).cast());
                        arrived_ns = Some(at.tv_sec as u64 * 1_000_000_000 + at.tv_nsec as u64);
                    }
                    header = libc::CMSG_NXTHDR(&message, header);
                }
                let arrived_ns = arrived_ns.ok_or("a packet without its kernel timestamp")?;
                let packet = &buffer[..received as usize];
                // IPv4 header length, then the 8-byte UDP header.
                let header_bytes = usize::from(packet.first().ok_or("an empty packet")? & 0x0F) * 4;
                let payload = packet
                    .get(header_bytes + 8..)
                    .ok_or("a packet shorter than its headers")?;
                Ok(Some((payload, arrived_ns)))
            }
        }
    }

    /// A classic BPF program on the IPv4 header (a `SOCK_DGRAM` packet
    /// socket starts there): accept unfragmented UDP to `port`.
    fn filter(port: u16) -> Vec<libc::sock_filter> {
        let op = |code: u16, jt: u8, jf: u8, k: u32| libc::sock_filter { code, jt, jf, k };
        const LD_B_ABS: u16 = 0x30;
        const LD_H_ABS: u16 = 0x28;
        const LDX_B_MSH: u16 = 0xb1;
        const LD_H_IND: u16 = 0x48;
        const JEQ_K: u16 = 0x15;
        const JSET_K: u16 = 0x45;
        const RET_K: u16 = 0x06;
        // Jumps count instructions skipped: drop is the last (index 8).
        vec![
            op(LD_B_ABS, 0, 0, 9),            // protocol
            op(JEQ_K, 0, 6, 17),              // UDP, else drop
            op(LD_H_ABS, 0, 0, 6),            // flags and fragment offset
            op(JSET_K, 4, 0, 0x1FFF),         // a later fragment: drop
            op(LDX_B_MSH, 0, 0, 0),           // X = IPv4 header length
            op(LD_H_IND, 0, 0, 2),            // UDP destination port
            op(JEQ_K, 0, 1, u32::from(port)), // the port, else drop
            op(RET_K, 0, 0, 65_535),          // accept
            op(RET_K, 0, 0, 0),               // drop
        ]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn strings(args: &[&str]) -> Vec<String> {
        args.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn keys_read_and_argument_bounds_hold() {
        let token = base58_32("TokenkegQfeZyiNwAJbNbGKPFXCWuBvf9Ss623VQ5DA").unwrap();
        assert_eq!(hex(&token[..4]), "06ddf6e1");
        assert!(base58_32("0OIl").is_err(), "not base58");
        let program = "TokenkegQfeZyiNwAJbNbGKPFXCWuBvf9Ss623VQ5DA";
        let measure = |seconds: &str| {
            strings(&[
                "measure",
                "--interface",
                "bond0",
                "--port",
                "8001",
                "--seconds",
                seconds,
                "--program",
                program,
                "--out",
                "x",
            ])
        };
        assert!(
            parse_args(&measure("901")).is_err(),
            "past the capture bound"
        );
        assert_eq!(parse_args(&measure("60")).unwrap().programs, vec![token]);
        let dump = |seconds: &str| {
            strings(&[
                "dump",
                "--interface",
                "bond0",
                "--port",
                "8001",
                "--seconds",
                seconds,
                "--out",
                "x",
            ])
        };
        assert!(parse_args(&dump("121")).is_err(), "past the dump bound");
        assert!(parse_args(&dump("120")).is_ok());
        assert!(
            parse_args(&strings(&["replay", "--program", program, "--out", "x"])).is_err(),
            "no input"
        );
    }
}
