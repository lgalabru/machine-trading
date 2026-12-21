//! `mtx-shredtap`: when transactions become readable from the shreds
//! arriving at a validator's TVU port.
//!
//! ```text
//! mtx-shredtap measure --interface I --port P --seconds S --program B58... --out OUT.tsv
//! mtx-shredtap dump    --interface I --port P --seconds S --out SHREDS.bin
//! mtx-shredtap replay  --input SHREDS.bin --program B58... --out OUT.tsv
//! mtx-shredtap serve   --interface I --port P --program B58... --socket PATH [--rpc URL]
//!                      [--core N] [--verify-core M]
//! ```
//!
//! `serve` runs until stopped: every transaction calling a given program
//! goes once to the runtime's socket (`mtx_runtime::live::shredtap`), as
//! early as its shreds allow, as a candidate whose signature's verdict
//! follows ([`mtx_shredtap::verify`]). `--core` pins the capture to a core
//! of its own, where it spins briefly for the next packet before it
//! parks; `--verify-core` pins the signature checks. A v0
//! transaction's lookup tables are resolved first ([`mtx_shredtap::lookup`]),
//! from the node at `--rpc` (default: the validator's own, at
//! [`DEFAULT_RPC`]); `--rpc none` sends none of them.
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
/// How long a capture on a core of its own spins for the next packet before
/// it parks: shreds come in bursts of a few within tens of microseconds,
/// and at about 4,400 packets a second this spins a fifth of the core at
/// most.
#[cfg(target_os = "linux")]
const SPIN: std::time::Duration = std::time::Duration::from_micros(50);
/// The node `serve` reads lookup tables from: the validator it runs beside.
const DEFAULT_RPC: &str = "http://127.0.0.1:8899";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mode {
    Measure,
    Dump,
    Replay,
    Serve,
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
    /// The runtime's socket, for `serve`.
    socket: String,
    /// The node lookup tables are read from, for `serve`; empty: none.
    rpc: String,
    /// The core the capture runs on, alone, for `serve`.
    core: Option<usize>,
    /// The core the signature checks run on, for `serve`.
    verify_core: Option<usize>,
}

const USAGE: &str = "usage: mtx-shredtap measure|dump|replay (see the source's header)";

fn parse_args(args: &[String]) -> Result<Args, String> {
    let mut it = args.iter();
    let mode = match it.next().map(String::as_str) {
        Some("measure") => Mode::Measure,
        Some("dump") => Mode::Dump,
        Some("replay") => Mode::Replay,
        Some("serve") => Mode::Serve,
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
        socket: String::new(),
        rpc: DEFAULT_RPC.into(),
        core: None,
        verify_core: None,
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
            "--socket" => parsed.socket = value.clone(),
            "--rpc" if value == "none" => parsed.rpc.clear(),
            "--rpc" => parsed.rpc = value.clone(),
            "--core" => parsed.core = Some(value.parse::<usize>().map_err(|e| e.to_string())?),
            "--verify-core" => {
                parsed.verify_core = Some(value.parse::<usize>().map_err(|e| e.to_string())?)
            }
            other => return Err(format!("unknown flag {other}")),
        }
    }
    if mode == Mode::Serve {
        if parsed.socket.is_empty() || parsed.interface.is_empty() || parsed.port == 0 {
            return Err("serve needs --interface, --port and --socket".into());
        }
        if parsed.programs.is_empty() || parsed.programs.len() > PROGRAMS_MAX {
            return Err(format!("--program: 1 to {PROGRAMS_MAX}"));
        }
        if parsed.core.is_some() && parsed.core == parsed.verify_core {
            return Err(
                "--core and --verify-core: two cores, or the capture waits on the checks".into(),
            );
        }
        return Ok(parsed);
    }
    if parsed.out.is_empty() && !(mode == Mode::Replay && !parsed.socket.is_empty()) {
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
        let mut rebuild = self.recovery.push(payload);
        let rebuilt = rebuild.all();
        self.recovery.tally(&rebuild);
        let as_came = shred::parse(payload).is_ok().then_some(payload);
        let mut window = Vec::new();
        for packet in as_came.into_iter().chain(rebuilt.iter().map(Vec::as_slice)) {
            let Ok(parsed) = shred::parse(packet) else {
                continue;
            };
            self.data_shreds += 1;
            let data = &packet[parsed.data_start..parsed.data_end];
            let decoded_now = self.assembler.push(parsed, data, arrived_ns);
            let span = self.assembler.span_into(
                parsed.slot,
                parsed.index,
                parsed.index,
                WINDOW_SHREDS,
                &mut window,
            );
            if span.is_some() {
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
                    decoded.transaction.uses_lookup_tables()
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
                if !scan::verified(data, &transaction) {
                    continue;
                }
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
    if args.mode == Mode::Serve {
        return serve(&args);
    }
    // A dump through the live tap, into a socket: the serve path, offline.
    if args.mode == Mode::Replay && !args.socket.is_empty() {
        let mut tap = Tap::new(&args)?;
        let mut reader = std::io::BufReader::new(
            std::fs::File::open(&args.input).map_err(|e| format!("{}: {e}", args.input))?,
        );
        let mut header = [0u8; RECORD_HEADER_BYTES];
        let mut payload = vec![0u8; shred::SHRED_BYTES_MAX];
        loop {
            match reader.read_exact(&mut header) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => break,
                Err(e) => return Err(e.to_string()),
            }
            let len = usize::from(u16::from_le_bytes([header[8], header[9]]));
            let payload = payload
                .get_mut(..len)
                .ok_or("a record longer than a packet")?;
            reader.read_exact(payload).map_err(|e| e.to_string())?;
            let arrived_ns = u64::from_le_bytes(header[..8].try_into().expect("8 bytes"));
            tap.datagram(payload, arrived_ns, now_ns());
        }
        eprintln!("mtx-shredtap: {:?}", tap.counts);
        eprintln!(
            "mtx-shredtap receipt to send p50/p90/max: {}",
            tap.take_reader()
        );
        return Ok(());
    }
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
        Mode::Serve => unreachable!("served above"),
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
    // `serve` has no end: zero seconds runs until the process is stopped.
    let deadline = (args.seconds > 0)
        .then(|| std::time::Instant::now() + std::time::Duration::from_secs(args.seconds));
    let mut buffer = [0u8; 2048];
    // On a core of its own the capture spins a moment for the next packet
    // before it parks: a burst's next shred is taken without a wake.
    let spins = args.core.is_some();
    let mut idle_since = std::time::Instant::now();
    while deadline.is_none_or(|deadline| std::time::Instant::now() < deadline) {
        let wait = if spins && idle_since.elapsed() < SPIN {
            capture::Wait::No
        } else {
            capture::Wait::Yes
        };
        match socket.receive(&mut buffer, wait)? {
            Some((payload, arrived_ns)) => {
                each(payload, arrived_ns)?;
                idle_since = std::time::Instant::now();
            }
            None if wait == capture::Wait::No => std::hint::spin_loop(),
            None => idle_since = std::time::Instant::now(),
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

    /// Whether a receive waits for a packet, or returns at once without one.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum Wait {
        Yes,
        No,
    }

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
        /// nanoseconds since the epoch; `None` after a wait with none (at
        /// once without [`Wait::Yes`]), or for a packet this host sent.
        pub fn receive<'b>(
            &self,
            buffer: &'b mut [u8],
            wait: Wait,
        ) -> Result<Option<(&'b [u8], u64)>, String> {
            let flags = match wait {
                Wait::Yes => 0,
                Wait::No => libc::MSG_DONTWAIT,
            };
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
                let received = libc::recvmsg(self.fd, &mut message, flags);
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
                let arrived_ns =
                    timestamp_ns(&message).ok_or("a packet without its kernel timestamp")?;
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

    /// The kernel's arrival time in a received message's control data, in
    /// nanoseconds since the epoch.
    ///
    /// # Safety
    /// `message` must be a header a receive filled, its control buffer alive.
    pub unsafe fn timestamp_ns(message: &libc::msghdr) -> Option<u64> {
        // SAFETY: the caller's contract; the walk stays within
        // `msg_controllen`, as the CMSG macros guarantee.
        unsafe {
            let mut header = libc::CMSG_FIRSTHDR(message);
            while !header.is_null() {
                if (*header).cmsg_level == libc::SOL_SOCKET
                    && (*header).cmsg_type == libc::SCM_TIMESTAMPNS
                {
                    let at: libc::timespec =
                        std::ptr::read_unaligned(libc::CMSG_DATA(header).cast());
                    return Some(at.tv_sec as u64 * 1_000_000_000 + at.tv_nsec as u64);
                }
                header = libc::CMSG_NXTHDR(message, header);
            }
            None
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

/// The live tap: shreds in, each transaction calling a watched program out
/// to the runtime once, by whichever path reads it first: sent as a
/// candidate at once, its signature's verdict following from the checker.
struct Tap {
    recovery: Recovery,
    assembler: Assembler,
    keys: scan::Keys,
    programs: Vec<[u8; 32]>,
    seen: std::collections::HashSet<[u8; 64]>,
    socket: std::os::unix::net::UnixDatagram,
    path: String,
    /// Lookup tables, when a node to read them from was given.
    tables: Option<mtx_shredtap::lookup::Tables>,
    counts: TapCounts,
    /// Nanoseconds each resolution of a transaction's lookups took.
    resolving: Latency,
    /// Each part of a packet's work that sent a transaction, by [`Part`].
    parts: [Latency; Part::COUNT],
    /// Checks each sent candidate's signature off this thread.
    verifier: mtx_shredtap::verify::Verifier,
    /// The window an early search joins, kept to reuse its allocation.
    window: Vec<u8>,
    /// Each sent transaction's time from its packet's receipt to its send,
    /// by [`Found`].
    reader: [Latency; Found::COUNT],
    /// Where watched keys start in each kept shred.
    hits: Hits,
}

/// Where watched keys start in each kept shred of the recent slots, found
/// once per shred: `(index, offset in its data)`. Bounded as the
/// assembler's slots are, oldest slot first out.
#[derive(Default)]
struct Hits {
    slots: std::collections::VecDeque<u64>,
    by_slot: std::collections::HashMap<u64, std::collections::BTreeSet<(u32, u32)>>,
}

impl Hits {
    /// Keys in a slot at most: a busy slot's watched transactions name a
    /// few thousand watched keys.
    const PER_SLOT_MAX: usize = 1 << 16;

    /// Find the watched keys starting in shred `index`, including those
    /// that cross into it from the one before or out of it into the next.
    fn scan(&mut self, assembler: &Assembler, keys: &scan::Keys, slot: u64, index: u32) {
        const KEY_BYTES: usize = 32;
        let Some(own) = assembler.data(slot, index) else {
            return;
        };
        let before = index
            .checked_sub(1)
            .and_then(|previous| assembler.data(slot, previous))
            .map(|data| &data[data.len().saturating_sub(KEY_BYTES - 1)..])
            .unwrap_or(&[]);
        let after = assembler
            .data(slot, index + 1)
            .map(|data| &data[..data.len().min(KEY_BYTES - 1)])
            .unwrap_or(&[]);
        let mut joined = Vec::with_capacity(before.len() + own.len() + after.len());
        joined.extend_from_slice(before);
        joined.extend_from_slice(own);
        joined.extend_from_slice(after);
        if !self.by_slot.contains_key(&slot) {
            if self.slots.len() == mtx_shredtap::assemble::SLOTS_MAX {
                let oldest = self.slots.pop_front().expect("a full queue has an oldest");
                self.by_slot.remove(&oldest);
            }
            self.slots.push_back(slot);
        }
        let found = self.by_slot.entry(slot).or_default();
        for hit in keys.hits(&joined) {
            if found.len() == Self::PER_SLOT_MAX {
                break;
            }
            // A key starting in the bytes before is the previous shred's;
            // one starting past this shred's end is the next's, found when
            // that one is scanned.
            let place = if hit < before.len() {
                index.checked_sub(1).map(|previous| {
                    (
                        previous,
                        (own_len_of(assembler, slot, previous) - before.len() + hit) as u32,
                    )
                })
            } else if hit - before.len() < own.len() {
                Some((index, (hit - before.len()) as u32))
            } else {
                None
            };
            if let Some(place) = place {
                found.insert(place);
            }
        }
        assert!(
            self.slots.len() <= mtx_shredtap::assemble::SLOTS_MAX,
            "bounded slots"
        );
    }

    /// A key whose transaction was read whole: no later shred completes it.
    fn resolve(&mut self, slot: u64, place: (u32, u32)) {
        if let Some(found) = self.by_slot.get_mut(&slot) {
            found.remove(&place);
        }
    }

    /// The keys found in the shreds within `around` of `index`, not yet
    /// read whole.
    fn around(&self, slot: u64, index: u32, around: u32) -> Vec<(u32, u32)> {
        let Some(found) = self.by_slot.get(&slot) else {
            return Vec::new();
        };
        let low = (index.saturating_sub(around), 0);
        let high = (index.saturating_add(around), u32::MAX);
        found.range(low..=high).copied().collect()
    }
}

/// The length of shred `index`'s data, which a key found in its last bytes
/// is placed by.
fn own_len_of(assembler: &Assembler, slot: u64, index: u32) -> usize {
    assembler.data(slot, index).map_or(0, <[u8]>::len)
}

/// How a sent transaction was found: in a shred as it came or one rebuilt
/// from its batch's parity, early (inside the shreds around it) or in a
/// whole data set.
#[derive(Debug, Clone, Copy)]
enum Found {
    CameEarly,
    CameBatch,
    RebuiltEarly,
    RebuiltBatch,
}

impl Found {
    const COUNT: usize = 4;
    const ALL: [Found; Found::COUNT] = [
        Found::CameEarly,
        Found::CameBatch,
        Found::RebuiltEarly,
        Found::RebuiltBatch,
    ];

    fn of(is_rebuilt: bool, is_early: bool) -> Self {
        match (is_rebuilt, is_early) {
            (false, true) => Found::CameEarly,
            (false, false) => Found::CameBatch,
            (true, true) => Found::RebuiltEarly,
            (true, false) => Found::RebuiltBatch,
        }
    }

    fn name(self) -> &'static str {
        match self {
            Found::CameEarly => "came early",
            Found::CameBatch => "came batch",
            Found::RebuiltEarly => "rebuilt early",
            Found::RebuiltBatch => "rebuilt batch",
        }
    }
}

/// The parts of a packet's work, timed when it sent a transaction.
#[derive(Debug, Clone, Copy)]
enum Part {
    /// Reed-Solomon recovery of missing data shreds.
    Recovery,
    /// Parsing the shred and storing it in its slot.
    Assemble,
    /// Joining the window around it and finding watched transactions.
    Scan,
    /// Resolving lookups, encoding and sending to the runtime, and handing
    /// the signature to the checker ([`mtx_shredtap::verify`]).
    Send,
}

impl Part {
    const COUNT: usize = 4;
    const ALL: [Part; Part::COUNT] = [Part::Recovery, Part::Assemble, Part::Scan, Part::Send];

    fn name(self) -> &'static str {
        match self {
            Part::Recovery => "recovery",
            Part::Assemble => "assemble",
            Part::Scan => "scan",
            Part::Send => "send",
        }
    }
}

/// Nanoseconds spent in each [`Part`] of one packet.
#[derive(Default)]
struct PartClock {
    spent: [u64; Part::COUNT],
}

impl PartClock {
    fn time<T>(&mut self, part: Part, work: impl FnOnce() -> T) -> T {
        let started = std::time::Instant::now();
        let out = work();
        let nanos = u64::try_from(started.elapsed().as_nanos()).unwrap_or(u64::MAX);
        self.spent[part as usize] = self.spent[part as usize].saturating_add(nanos);
        out
    }
}

#[derive(Debug, Default)]
struct TapCounts {
    packets: u64,
    early: u64,
    batch: u64,
    /// Found, but without the bytes or the key its signature check needs.
    uncheckable: u64,
    /// Found, but past the datagram's bounds or with an index past its
    /// keys: bytes misread as a transaction, mostly.
    unencodable: u64,
    send_failed: u64,
    /// v0 transactions whose lookup tables were resolved, and sent.
    lookups_resolved: u64,
    /// v0 transactions held back: a table not read yet. The next one
    /// through the same table, or the batch path's copy, finds it.
    lookups_unresolved: u64,
    /// v0 transactions not sent: no node to read tables from.
    lookups_skipped: u64,
}

impl Tap {
    /// Signatures remembered to send each once: minutes of DEX transactions.
    const SEEN_MAX: usize = 1 << 20;

    /// One captured datagram: `arrived_ns` the kernel's arrival of it and
    /// `taken_ns` this process receiving it, both wall-clock nanoseconds,
    /// passed on with each transaction it makes readable
    /// ([`mtx_core::feed::ShredStamps`]). Returns how many transactions it
    /// sent.
    fn datagram(&mut self, payload: &[u8], arrived_ns: u64, taken_ns: u64) -> u64 {
        // A forged candidate's signature may yet come in a genuine copy.
        for signature in self.verifier.forged() {
            self.seen.remove(&signature);
        }
        let sent_before = self.counts.early + self.counts.batch;
        self.counts.packets += 1;
        let mut clock = PartClock::default();
        let stamps = (arrived_ns, taken_ns);
        let mut rebuild = clock.time(Part::Recovery, || self.recovery.push(payload));
        if let Ok(parsed) = shred::parse(payload) {
            let is_new = clock.time(Part::Assemble, || {
                let data = &payload[parsed.data_start..parsed.data_end];
                self.assembler.insert(parsed, data, arrived_ns)
            });
            if is_new {
                self.send_early(parsed.slot, parsed.index, false, stamps, &mut clock);
                let decoded = clock.time(Part::Assemble, || {
                    self.assembler.completed(parsed.slot, parsed.index)
                });
                self.send_decoded(decoded, false, stamps, &mut clock);
            }
        }
        // Rebuilt shreds are one batch's, rebuilt one at a time in index
        // order: each is kept and searched as it comes, so a transaction in
        // the batch's first missing shreds goes before the rest are rebuilt.
        // Only then are the sets they complete decoded, so no decoding
        // delays the early sends.
        let mut indexes = Vec::with_capacity(rebuild.remaining());
        let mut slot = None;
        while let Some(packet) = clock.time(Part::Recovery, || rebuild.next_shred()) {
            let Ok(parsed) = shred::parse(&packet) else {
                continue;
            };
            assert!(
                slot.is_none_or(|slot| slot == parsed.slot),
                "a batch is one slot's"
            );
            slot = Some(parsed.slot);
            let is_new = clock.time(Part::Assemble, || {
                let data = &packet[parsed.data_start..parsed.data_end];
                self.assembler.insert(parsed, data, arrived_ns)
            });
            if is_new {
                self.send_early(parsed.slot, parsed.index, true, stamps, &mut clock);
                indexes.push(parsed.index);
            }
        }
        self.recovery.tally(&rebuild);
        if let Some(slot) = slot {
            for index in indexes {
                let decoded = clock.time(Part::Assemble, || self.assembler.completed(slot, index));
                self.send_decoded(decoded, true, stamps, &mut clock);
            }
        }
        let sent = self.counts.early + self.counts.batch - sent_before;
        if sent > 0 {
            for part in Part::ALL {
                self.parts[part as usize].record(clock.spent[part as usize]);
            }
        }
        sent
    }

    /// Each way of finding a transaction's receipt-to-send times since the
    /// last call, summarised.
    fn take_reader(&mut self) -> String {
        let found: Vec<String> = Found::ALL
            .iter()
            .map(|found| format!("{} {}", found.name(), self.reader[*found as usize].take()))
            .collect();
        found.join(" | ")
    }

    /// Search the shreds around `indexes` (ascending, one slot's) for
    /// watched transactions and send each new one: one window over each run
    /// of shreds they make.
    /// Search around shred `index` of `slot`, just kept, for watched
    /// transactions and send each new one. Its watched keys are found once,
    /// scanning only its own bytes and the key-length edges of its
    /// neighbours (`Hits`); then every key found within the window around
    /// it, its own or a neighbour's still unread, is read in a window of its
    /// own: a shred kept between two others completes transactions found in
    /// neither. A shred is scanned once, not once per window it falls in.
    fn send_early(
        &mut self,
        slot: u64,
        index: u32,
        is_rebuilt: bool,
        (arrived_ns, taken_ns): (u64, u64),
        clock: &mut PartClock,
    ) {
        // Taken while the window is read, so `send` can borrow the tap.
        let mut window = std::mem::take(&mut self.window);
        let located = clock.time(Part::Scan, || {
            self.hits.scan(&self.assembler, &self.keys, slot, index);
            let mut located = Vec::new();
            for (at, offset) in self.hits.around(slot, index, WINDOW_SHREDS) {
                let Some(base) = self
                    .assembler
                    .window_at(slot, at, WINDOW_SHREDS, &mut window)
                else {
                    continue;
                };
                let hit = base + offset as usize;
                let found = scan::locate(&window, hit);
                // Read whole: no later shred can complete it again.
                if !found.is_empty() {
                    self.hits.resolve(slot, (at, offset));
                }
                for transaction in found {
                    if !self.seen.contains(&transaction.signature) {
                        let signed = scan::message_at(&window, 0, &transaction).map(<[u8]>::to_vec);
                        located.push((transaction, signed));
                    }
                }
            }
            located
        });
        self.window = window;
        for (transaction, signed) in located {
            // A copy found twice around one shred goes once.
            if self.seen.contains(&transaction.signature) {
                continue;
            }
            let sent = clock.time(Part::Send, || {
                self.send(
                    slot,
                    &transaction,
                    signed.as_deref(),
                    (arrived_ns, taken_ns),
                )
            });
            if sent {
                self.counts.early += 1;
                self.reader[Found::of(is_rebuilt, true) as usize]
                    .record(now_ns().saturating_sub(taken_ns));
            }
        }
    }

    /// Send each new watched transaction of the data sets just completed.
    fn send_decoded(
        &mut self,
        decoded: Vec<mtx_shredtap::assemble::Decoded>,
        is_rebuilt: bool,
        (arrived_ns, taken_ns): (u64, u64),
        clock: &mut PartClock,
    ) {
        for found in decoded {
            let watched = found
                .transaction
                .keys
                .iter()
                .any(|k| self.programs.contains(k));
            if !watched || self.seen.contains(&found.transaction.signature) {
                continue;
            }
            // Readable once the last of its shreds arrived.
            let arrived = if found.readable_ns > 0 {
                found.readable_ns
            } else {
                arrived_ns
            };
            let signed = scan::message_at(&found.raw, found.transaction.start, &found.transaction);
            let sent = clock.time(Part::Send, || {
                self.send(found.slot, &found.transaction, signed, (arrived, taken_ns))
            });
            if sent {
                self.counts.batch += 1;
                self.reader[Found::of(is_rebuilt, false) as usize]
                    .record(now_ns().saturating_sub(taken_ns));
            }
        }
    }

    /// Sends `transaction` to the runtime as a candidate, its lookup tables
    /// resolved, and hands its signature over `signed` to the checker, whose
    /// verdict follows; whether the candidate went. One held back isn't
    /// marked seen, so a later copy of it (the batch path's) can still go
    /// once its tables are read; nor, once its verdict comes, is a forged one.
    fn send(
        &mut self,
        slot: u64,
        transaction: &mtx_shredtap::wire::Transaction,
        signed: Option<&[u8]>,
        (arrived_ns, taken_ns): (u64, u64),
    ) -> bool {
        let (Some(signed), Some(payer)) = (signed, transaction.keys.first()) else {
            self.counts.uncheckable += 1;
            return false;
        };
        let Some(account_keys) = self.keys_of(transaction) else {
            return false;
        };
        let message = mtx_core::feed::DeshredTransaction {
            slot,
            signature: transaction.signature,
            account_keys,
            instructions: transaction
                .instructions
                .iter()
                .map(|i| mtx_core::feed::CompiledInstruction {
                    program: i.program,
                    accounts: i.accounts.clone(),
                    data: i.data.clone(),
                })
                .collect(),
            shreds: None,
            stamps: Some(mtx_core::feed::ShredStamps {
                arrived_ns,
                taken_ns,
                // Encoding and the send follow at once: microseconds.
                sent_ns: mtx_core::feed::ShredStamps::now_ns(),
                received_ns: 0,
                decoded_ns: 0,
                verified_ns: 0,
            }),
        };
        let Some(bytes) =
            mtx_core::feed::datagram::encode(&message, mtx_core::feed::datagram::Kind::Candidate)
        else {
            self.counts.unencodable += 1;
            return false;
        };
        if self.seen.len() == Self::SEEN_MAX {
            self.seen.clear();
        }
        self.seen.insert(transaction.signature);
        // The runtime may be reloading: a datagram it misses costs an early
        // signal, and the validator's own copy still comes.
        let is_sent = self.socket.send_to(&bytes, &self.path).is_ok();
        if !is_sent {
            self.counts.send_failed += 1;
        }
        // Checked even when the candidate didn't go: a verified copy alone
        // is a transaction the runtime can act on.
        self.verifier.check(mtx_shredtap::verify::Check {
            payer: *payer,
            signature: transaction.signature,
            message: signed.to_vec(),
            datagram: bytes,
        });
        is_sent
    }

    /// Every key `transaction` uses, static then loaded; `None` when its
    /// tables can't be read now (counted).
    fn keys_of(&mut self, transaction: &mtx_shredtap::wire::Transaction) -> Option<Vec<[u8; 32]>> {
        if !transaction.uses_lookup_tables() {
            return Some(transaction.keys.clone());
        }
        let Some(tables) = self.tables.as_mut() else {
            self.counts.lookups_skipped += 1;
            return None;
        };
        let started = std::time::Instant::now();
        let resolved = tables.resolve(transaction);
        self.resolving
            .record(u64::try_from(started.elapsed().as_nanos()).unwrap_or(u64::MAX));
        match resolved {
            Some(keys) => {
                self.counts.lookups_resolved += 1;
                Some(keys)
            }
            None => {
                self.counts.lookups_unresolved += 1;
                None
            }
        }
    }
}

impl Tap {
    fn new(args: &Args) -> Result<Self, String> {
        Ok(Tap {
            recovery: Recovery::default(),
            assembler: Assembler::default(),
            keys: scan::Keys::new(&args.programs),
            programs: args.programs.clone(),
            seen: std::collections::HashSet::new(),
            socket: {
                // Never block the capture on a slow runtime: a full queue
                // costs one datagram, counted, and the validator's copy comes.
                let socket =
                    std::os::unix::net::UnixDatagram::unbound().map_err(|e| e.to_string())?;
                socket.set_nonblocking(true).map_err(|e| e.to_string())?;
                socket
            },
            path: args.socket.clone(),
            tables: if args.rpc.is_empty() {
                None
            } else {
                Some(mtx_shredtap::lookup::Tables::start(&args.rpc)?)
            },
            counts: TapCounts::default(),
            resolving: Latency::default(),
            parts: Default::default(),
            verifier: mtx_shredtap::verify::Verifier::start(&args.socket, args.verify_core)?,
            window: Vec::new(),
            reader: Default::default(),
            hits: Hits::default(),
        })
    }
}

/// Microsecond samples over a reporting window, summarised as p50, p90 and
/// max: bounded, so a busy minute can't grow it.
#[derive(Debug, Default)]
struct Latency {
    samples: Vec<u32>,
}

impl Latency {
    /// Samples kept a window: a few minutes of shreds at mainnet's rate.
    const SAMPLES_MAX: usize = 1 << 20;

    fn record(&mut self, nanos: u64) {
        if self.samples.len() < Self::SAMPLES_MAX {
            self.samples
                .push(u32::try_from(nanos / 1_000).unwrap_or(u32::MAX));
        }
    }

    /// `p50/p90/max us (n)`, and the window starts again.
    fn take(&mut self) -> String {
        let mut samples = std::mem::take(&mut self.samples);
        if samples.is_empty() {
            return "none".into();
        }
        samples.sort_unstable();
        let at = |q: usize| samples[(samples.len() - 1) * q / 100];
        format!("{}/{}/{} us (n {})", at(50), at(90), at(100), samples.len())
    }
}

fn now_ns() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |since| {
            u64::try_from(since.as_nanos()).unwrap_or(u64::MAX)
        })
}

fn serve(args: &Args) -> Result<(), String> {
    if let Some(core) = args.core {
        let is_pinned = mtx_shredtap::pin::current_thread(core);
        eprintln!("mtx-shredtap: capture on core {core}: pinned {is_pinned}");
    }
    let mut tap = Tap::new(args)?;
    let mut reported = std::time::Instant::now();
    // Kernel arrival to our receive, for every packet and for the packets
    // that completed a transaction sent; receive to sent; and the sum.
    let (mut queue_all, mut queue, mut work, mut total) = (
        Latency::default(),
        Latency::default(),
        Latency::default(),
        Latency::default(),
    );
    capture_for(args, |payload, arrived_ns| {
        let received_ns = now_ns();
        let started = std::time::Instant::now();
        let sent = tap.datagram(payload, arrived_ns, received_ns);
        let queued = received_ns.saturating_sub(arrived_ns);
        queue_all.record(queued);
        if sent > 0 {
            let worked = u64::try_from(started.elapsed().as_nanos()).unwrap_or(u64::MAX);
            queue.record(queued);
            work.record(worked);
            total.record(queued + worked);
        }
        if reported.elapsed() >= std::time::Duration::from_secs(60) {
            reported = std::time::Instant::now();
            eprintln!("mtx-shredtap: {:?}", tap.counts);
            eprintln!(
                "mtx-shredtap lookups: {} tables held, resolving p50/p90/max {}",
                tap.tables
                    .as_ref()
                    .map_or(0, mtx_shredtap::lookup::Tables::len),
                tap.resolving.take()
            );
            let parts: Vec<String> = Part::ALL
                .iter()
                .map(|part| format!("{} {}", part.name(), tap.parts[*part as usize].take()))
                .collect();
            eprintln!(
                "mtx-shredtap work by part p50/p90/max: {}",
                parts.join(" | ")
            );
            eprintln!(
                "mtx-shredtap receipt to send p50/p90/max: {}",
                tap.take_reader()
            );
            let checks = tap.verifier.counts();
            let mut took = Latency::default();
            for micros in tap.verifier.took_us() {
                took.record(u64::from(micros) * 1_000);
            }
            eprintln!(
                "mtx-shredtap checks: verified {}, forged {}, inline {}, verdicts not taken {}, check p50/p90/max {}",
                checks.verified.load(std::sync::atomic::Ordering::Relaxed),
                checks.forged.load(std::sync::atomic::Ordering::Relaxed),
                checks.inline.load(std::sync::atomic::Ordering::Relaxed),
                checks
                    .send_failed
                    .load(std::sync::atomic::Ordering::Relaxed),
                took.take()
            );
            eprintln!(
                "mtx-shredtap latency p50/p90/max: recvmsg queue {} | sending packets: queue {}, work {}, total {}",
                queue_all.take(),
                queue.take(),
                work.take(),
                total.take()
            );
        }
        Ok(())
    })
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
        let serve = |extra: &[&str]| {
            let mut args = strings(&[
                "serve",
                "--interface",
                "bond0",
                "--port",
                "8001",
                "--socket",
                "/tmp/s",
                "--program",
                program,
            ]);
            args.extend(strings(extra));
            parse_args(&args).unwrap()
        };
        assert_eq!(serve(&[]).rpc, DEFAULT_RPC, "the validator's own node");
        assert_eq!(serve(&["--rpc", "none"]).rpc, "", "no lookup tables read");
        assert_eq!(
            serve(&["--rpc", "http://10.0.0.1:8899"]).rpc,
            "http://10.0.0.1:8899"
        );
    }
}
