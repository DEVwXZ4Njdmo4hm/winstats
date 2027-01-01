//! Short-lived, local TCP/UDP accounting for the network popup.
//! Only the event's PID, byte count and time are consumed. No packet contents,
//! addresses or trace files are retained, and this code never opens a socket.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{ERROR_ACCESS_DENIED, ERROR_PRIVILEGE_NOT_HELD, ERROR_SUCCESS, GetLastError, WIN32_ERROR};
use windows::Win32::System::Diagnostics::Etw::*;
use windows::core::{GUID, PCWSTR, PWSTR};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Status {
    #[default]
    Collecting,
    Ready,
    AccessDenied,
    Unavailable,
}

fn failure(error: WIN32_ERROR) -> Status {
    match error {
        ERROR_ACCESS_DENIED | ERROR_PRIVILEGE_NOT_HELD => Status::AccessDenied,
        _ => Status::Unavailable,
    }
}

#[derive(Default, Debug, Clone, Copy)]
pub(super) struct Traffic {
    pub rx: u64,
    pub tx: u64,
    // ProcessTrace converts timestamps to FILETIME unless RAW_TIMESTAMP is set.
    pub first: i64,
}

impl Traffic {
    fn add(&mut self, other: Self) {
        self.rx = self.rx.saturating_add(other.rx);
        self.tx = self.tx.saturating_add(other.tx);
        if self.first == 0 || other.first < self.first {
            self.first = other.first;
        }
    }
}

pub(super) type Counts = HashMap<u32, Traffic>;
const MAX_PIDS: usize = 8192;
const LOST_EVENT: GUID = GUID::from_u128(0x6a399ae0_4bc6_4de9_870b_3657f8947e7e);

#[derive(Default)]
struct Tally {
    status: Status,
    started: Option<Instant>,
    counts: Counts,
    lost: bool,
}

impl Tally {
    fn add(&mut self, pid: u32, traffic: Traffic) {
        if self.counts.len() >= MAX_PIDS && !self.counts.contains_key(&pid) {
            self.lost = true;
            return;
        }
        self.counts.entry(pid).or_default().add(traffic);
    }

    fn drain(&mut self, now: Instant, interval: Duration) -> Option<(Duration, Counts)> {
        let elapsed = now.checked_duration_since(self.started?)?;
        if elapsed + Duration::from_millis(50) < interval || elapsed.is_zero() {
            return None;
        }
        self.started = Some(now);
        if std::mem::take(&mut self.lost) {
            self.counts.clear();
            self.status = Status::Unavailable;
            return None;
        }
        self.status = Status::Ready;
        Some((elapsed, std::mem::take(&mut self.counts)))
    }
}

// TCP/IP and UDP/IP v2 share a PID and size prefix. The header PID may be a
// system worker. Exclude connect, disconnect, retransmit and TCP copy events.
fn decode(header: &EVENT_HEADER, prefix: &[u8; 8]) -> Option<(u32, Traffic)> {
    let descriptor = &header.EventDescriptor;
    if (header.ProviderId != TcpIpGuid && header.ProviderId != UdpIpGuid)
        || descriptor.Version != 2 || header.TimeStamp <= 0
    {
        return None;
    }
    let [a, b, c, d, e, f, g, h] = *prefix;
    let pid = u32::from_le_bytes([a, b, c, d]);
    let bytes = u64::from(u32::from_le_bytes([e, f, g, h]));
    if pid == 0 || bytes == 0 {
        return None;
    }
    let (rx, tx) = match descriptor.Opcode {
        10 | 26 => (0, bytes),
        11 | 27 => (bytes, 0),
        _ => return None,
    };
    Some((pid, Traffic { rx, tx, first: header.TimeStamp }))
}

type Feed = Arc<Mutex<Tally>>;

unsafe extern "system" fn event(record: *mut EVENT_RECORD) {
    // The consumer thread holds the Arc until ProcessTrace returns.
    let Some(r) = (unsafe { record.as_ref() }) else { return };
    let Some(feed) = (unsafe { r.UserContext.cast::<Mutex<Tally>>().as_ref() }) else { return };
    let header = &r.EventHeader;
    if header.ProviderId == LOST_EVENT && matches!(header.EventDescriptor.Opcode, 32 | 33) {
        if let Ok(mut tally) = feed.lock() {
            tally.lost = true;
        }
        return;
    }
    if r.UserDataLength < 8 || r.UserData.is_null() {
        return;
    }
    let prefix = unsafe { r.UserData.cast::<[u8; 8]>().read_unaligned() };
    if let Some((pid, traffic)) = decode(header, &prefix) && let Ok(mut tally) = feed.lock() {
        tally.add(pid, traffic);
    }
}

// Use a dedicated SystemTraceProvider session, never the shared NT Kernel Logger.
// One fixed identity bounds the number of sessions even on abnormal termination.
const NAME: &str = "winstats.LocalProcessTraffic";
const SESSION_GUID: GUID = GUID::from_u128(0x14e3e294_b74b_462a_9a6f_1e9d47f03f68);

#[repr(C)]
struct Properties {
    trace: EVENT_TRACE_PROPERTIES,
    name: [u16; 128],
}

impl Properties {
    fn new() -> Self {
        let trace = EVENT_TRACE_PROPERTIES {
            Wnode: WNODE_HEADER {
                BufferSize: size_of::<Self>() as u32,
                Guid: SESSION_GUID,
                ClientContext: 1,
                Flags: WNODE_FLAG_TRACED_GUID,
                ..Default::default()
            },
            // Let ETW keep per-CPU buffers under high packet rates.
            BufferSize: 16,
            MinimumBuffers: 4,
            MaximumBuffers: 128,
            LogFileMode: EVENT_TRACE_SYSTEM_LOGGER_MODE | EVENT_TRACE_REAL_TIME_MODE,
            EnableFlags: EVENT_TRACE_FLAG_NETWORK_TCPIP,
            FlushTimer: 1,
            LoggerNameOffset: std::mem::offset_of!(Self, name) as u32,
            ..Default::default()
        };
        Self { trace, name: [0; 128] }
    }
}

struct Session(CONTROLTRACE_HANDLE);

impl Session {
    fn start(name: PCWSTR) -> Result<Self, Status> {
        let mut props = Properties::new();
        let mut handle = CONTROLTRACE_HANDLE::default();
        let rc = unsafe { StartTraceW(&mut handle, name, (&raw mut props).cast()) };
        if rc != ERROR_SUCCESS {
            // In particular, never attach to or stop an existing namesake.
            return Err(failure(rc));
        }
        Ok(Self(handle))
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        let mut props = Properties::new();
        // Only a successful StartTraceW can construct a Session.
        let rc = unsafe { ControlTraceW(self.0, PCWSTR::null(), (&raw mut props).cast(), EVENT_TRACE_CONTROL_STOP) };
        if rc != ERROR_SUCCESS {
            crate::log!("network process trace stop returned {}", rc.0);
        }
    }
}

// Separate the lifecycle lock from the event lock. Closing a popup only cancels
// the consumer. The worker performs the potentially slow session shutdown.
#[derive(Default)]
struct Control {
    wanted: Option<Feed>,
    reader: Option<PROCESSTRACE_HANDLE>,
    running: bool,
}

impl Control {
    fn wants(&self, feed: &Feed) -> bool {
        self.wanted.as_ref().is_some_and(|wanted| Arc::ptr_eq(wanted, feed))
    }

    fn close_reader(&mut self) {
        if let Some(reader) = self.reader.take() {
            // On Windows 10/11 a busy consumer returns ERROR_CTX_CLOSE_PENDING.
            // ProcessTrace will finish after draining the pending callbacks.
            unsafe { let _ = CloseTrace(reader); }
        }
    }
}

fn consume(control: &Mutex<Control>, feed: &Feed) -> Result<(), Status> {
    let mut name = crate::util::wide(NAME);
    let _session = Session::start(PCWSTR(name.as_ptr()))?;
    let mut log = EVENT_TRACE_LOGFILEW {
        LoggerName: PWSTR(name.as_mut_ptr()),
        Anonymous1: EVENT_TRACE_LOGFILEW_0 { ProcessTraceMode: PROCESS_TRACE_MODE_REAL_TIME | PROCESS_TRACE_MODE_EVENT_RECORD },
        Anonymous2: EVENT_TRACE_LOGFILEW_1 { EventRecordCallback: Some(event) },
        Context: Arc::as_ptr(feed).cast_mut().cast(),
        ..Default::default()
    };
    let reader = unsafe { OpenTraceW(&mut log) };
    if reader.Value == u64::MAX {
        return Err(failure(unsafe { GetLastError() }));
    }
    {
        let mut state = control.lock().unwrap();
        state.reader = Some(reader);
        if !state.wants(feed) {
            state.close_reader();
            return Ok(());
        }
        feed.lock().unwrap().started = Some(Instant::now());
    }

    // The logger name, context and callback state all outlive this blocking call.
    let rc = unsafe { ProcessTrace(&[reader], None, None) };
    let mut state = control.lock().unwrap();
    state.close_reader();
    if state.wants(feed) {
        return Err(failure(rc)); // exited without a close request
    }
    Ok(())
}

fn run(control: Arc<Mutex<Control>>) {
    loop {
        let feed = {
            let mut state = control.lock().unwrap();
            let Some(feed) = state.wanted.clone() else {
                state.running = false;
                return;
            };
            feed
        };
        if let Err(status) = consume(&control, &feed) {
            let mut tally = feed.lock().unwrap();
            tally.status = status;
            tally.started = None;
            tally.counts.clear();
        }
        let mut state = control.lock().unwrap();
        if state.wanted.is_none() || state.wants(&feed) {
            state.running = false;
            return;
        }
        // A quick reopen requested a fresh sample while the old session stopped.
    }
}

#[derive(Default)]
pub struct Monitor {
    control: Arc<Mutex<Control>>,
    worker: Option<JoinHandle<()>>,
    current: Option<Feed>,
    previous: Option<(Duration, Counts)>,
    rows: Vec<super::processes::ProcInfo>,
}

impl Monitor {
    pub fn active(&self) -> bool {
        self.current.is_some()
    }

    /// Release a finished thread's OS handle even if the popup is never reopened.
    pub fn reap(&mut self) {
        if self.worker.as_ref().is_some_and(JoinHandle::is_finished) {
            self.join();
        }
    }

    fn join(&mut self) {
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }

    pub fn shutdown(&mut self) {
        self.set_active(false);
        self.join();
    }

    pub fn set_active(&mut self, active: bool) {
        if active == self.active() {
            return;
        }
        self.previous = None;
        self.rows = Vec::new();
        self.current = active.then(Feed::default);
        let mut state = self.control.lock().unwrap();
        state.wanted = self.current.clone();
        if !active {
            state.close_reader();
        } else if !state.running {
            let control = Arc::clone(&self.control);
            match std::thread::Builder::new().name("network rates".into()).spawn(move || run(control)) {
                Ok(thread) => {
                    self.worker = Some(thread);
                    state.running = true;
                }
                Err(_) => {
                    self.current.as_ref().unwrap().lock().unwrap().status = Status::Unavailable;
                }
            }
        }
    }

    /// The process table alone uses the process refresh interval. Never take
    /// another interface counter sample or change CPU/disk rate baselines.
    pub fn update(&mut self, interval_ms: u32, procs: &mut super::processes::Processes, data: &mut super::MetricsData) {
        let Some(feed) = &self.current else { return };
        let interval = Duration::from_millis(u64::from(interval_ms.max(250)));
        let (batch, status) = {
            let mut tally = feed.lock().unwrap();
            let batch = tally.drain(Instant::now(), interval);
            (batch, tally.status)
        };
        let Some((mut elapsed, mut counts)) = batch else {
            if status != Status::Ready {
                data.net_process_status = status;
                self.previous = None;
                self.rows.clear();
                data.top_net.clear();
            }
            return;
        };
        // Sparse real-time ETW buffers flush once a second. At the 500 ms
        // setting, use a rolling pair of buckets to avoid alternating spikes.
        if elapsed < Duration::from_millis(950) {
            let last = self.previous.replace((elapsed, counts.clone()));
            if let Some((duration, old)) = last {
                elapsed += duration;
                for (pid, traffic) in old {
                    counts.entry(pid).or_default().add(traffic);
                }
            } else if counts.is_empty() {
                data.net_process_status = Status::Collecting;
                return;
            }
        } else {
            self.previous = None;
        }
        match procs.network_rows(&counts, elapsed.as_secs_f64()) {
            Some(rows) => {
                self.rows = rows;
                data.net_process_status = Status::Ready;
                self.filter(procs, data);
            }
            None => {
                self.rows.clear();
                data.top_net.clear();
                data.net_process_status = Status::Unavailable;
            }
        }
    }

    /// Refilter the same sample on a SYS/USER click, without restarting ETW.
    pub fn filter(&self, procs: &super::processes::Processes, data: &mut super::MetricsData) {
        data.top_net = ranked(&self.rows, procs.show_system, procs.show_user, data.top_n);
    }
}

impl Drop for Monitor {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn ranked(rows: &[super::processes::ProcInfo], system: bool, user: bool, n: usize) -> Vec<super::processes::ProcInfo> {
    let mut merged = HashMap::new();
    for p in rows.iter().filter(|p| if p.system { system } else { user }) {
        merged.entry(&p.name).and_modify(|row: &mut super::processes::ProcInfo| {
            row.net_tx += p.net_tx;
            row.net_rx += p.net_rx;
        }).or_insert_with(|| p.clone());
    }
    let mut list: Vec<_> = merged.into_values().collect();
    list.sort_unstable_by(|a, b| {
        (b.net_rx + b.net_tx).total_cmp(&(a.net_rx + a.net_tx)).then_with(|| a.name.cmp(&b.name))
    });
    list.truncate(n);
    list
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::metrics::{MetricsData, processes::{ProcInfo, Processes}};

    fn emit(feed: &Feed, guid: GUID, opcode: u8, version: u8, pid: u32, bytes: u32, length: u16) {
        let mut data = [pid, bytes];
        let mut r = EVENT_RECORD {
            UserContext: Arc::as_ptr(feed).cast_mut().cast(),
            UserData: data.as_mut_ptr().cast(),
            UserDataLength: length,
            ..Default::default()
        };
        r.EventHeader.ProviderId = guid;
        r.EventHeader.ProcessId = 777; // never use the kernel worker's identity
        r.EventHeader.EventDescriptor.Opcode = opcode;
        r.EventHeader.EventDescriptor.Version = version;
        r.EventHeader.TimeStamp = i64::MAX;
        unsafe { event(&raw mut r); }
    }

    #[test]
    fn network_events_decode_both_address_families_and_reject_bad_records() {
        let feed = Feed::default();
        for guid in [TcpIpGuid, UdpIpGuid] {
            for (op, size) in [(10, 10), (26, 20), (11, 40), (27, 80)] {
                emit(&feed, guid, op, 2, 42, size, 8);
            }
        }
        emit(&feed, TcpIpGuid, 14, 2, 42, 90, 8);
        emit(&feed, TcpIpGuid, 10, 2, 42, 90, 7);
        emit(&feed, UdpIpGuid, 11, 0, 42, 90, 8);
        emit(&feed, UdpIpGuid, 11, 2, 0, 90, 8);
        emit(&feed, GUID::zeroed(), 10, 2, 42, 90, 8);
        let tally = feed.lock().unwrap();
        assert_eq!(tally.counts.len(), 1);
        assert_eq!((tally.counts[&42].rx, tally.counts[&42].tx), (240, 60));
    }

    #[test]
    fn network_sample_uses_elapsed_time_and_recovers_after_loss() {
        let mut monitor = Monitor::default();
        let feed = Feed::default();
        monitor.current = Some(feed.clone());
        let mut procs = Processes::new(1, 5);
        let mut data = MetricsData { top_n: 5, ..Default::default() };
        let pid = std::process::id();
        let start = Instant::now();
        feed.lock().unwrap().started = Some(start);
        emit(&feed, TcpIpGuid, 10, 2, pid, 4096, 8);
        emit(&feed, UdpIpGuid, 27, 2, pid, 2048, 8);
        monitor.update(2000, &mut procs, &mut data);
        assert_eq!(data.net_process_status, Status::Collecting);
        feed.lock().unwrap().started = Some(Instant::now() - Duration::from_secs(2));
        monitor.update(2000, &mut procs, &mut data);
        assert_eq!(data.net_process_status, Status::Ready);
        let row = &data.top_net[0];
        assert_eq!(row.pid, pid);
        assert!((2000.0..=2048.0).contains(&row.net_tx));
        assert_eq!(row.net_tx, 2.0 * row.net_rx);
        let stale = Counts::from([(pid, Traffic { rx: 100, tx: 0, first: 1 })]);
        assert!(procs.network_rows(&stale, 1.0).unwrap().is_empty());
        emit(&feed, LOST_EVENT, 32, 0, 0, 0, 0);
        for expected in [Status::Unavailable, Status::Ready] {
            feed.lock().unwrap().started = Some(Instant::now() - Duration::from_secs(2));
            monitor.update(2000, &mut procs, &mut data);
            assert_eq!(data.net_process_status, expected);
            assert!(data.top_net.is_empty());
        }
    }

    #[test]
    fn permission_errors_replace_stale_network_rows_only() {
        let feed = Feed::default();
        let mut monitor = Monitor::default();
        monitor.current = Some(feed.clone());
        let mut procs = Processes::new(1, 5);
        for error in [ERROR_ACCESS_DENIED, ERROR_PRIVILEGE_NOT_HELD] {
            let mut data = MetricsData {
                top_net: vec![ProcInfo::default()], top_mem: vec![ProcInfo::default()],
                net_rx: 1024.0, net_tx: 256.0, ..Default::default()
            };
            feed.lock().unwrap().status = failure(error);
            monitor.update(5000, &mut procs, &mut data);
            assert_eq!(data.net_process_status, Status::AccessDenied);
            assert!(data.top_net.is_empty());
            assert_eq!(data.top_mem.len(), 1);
            assert_eq!((data.net_rx, data.net_tx), (1024.0, 256.0));
        }
    }

    #[test]
    fn network_rankings_filter_before_merging_and_sort_on_both_directions() {
        let row = |pid, name: &str, system, tx, rx| ProcInfo {
            pid, create_time: 10, name: name.into(), system, net_tx: tx, net_rx: rx,
            cpu: 0.0, mem: 0, io: 0.0, gpu: 0.0, vram: 0,
        };
        let rows = [row(1, "A", true, 0.0, 60.0), row(2, "B", false, 70.0, 10.0), row(3, "A", false, 30.0, 0.0)];
        let top = ranked(&rows, true, true, 1);
        assert_eq!(top.len(), 1);
        assert_eq!((top[0].name.as_str(), top[0].net_rx, top[0].net_tx), ("A", 60.0, 30.0));
        assert_eq!(ranked(&rows, false, true, 2)[0].pid, 2);
        assert_eq!(ranked(&rows, true, false, 2)[0].net_tx, 0.0);
    }

    #[test]
    #[ignore = "opens a temporary local Windows kernel network trace if permitted"]
    fn network_session_lifetime() {
        use std::thread::sleep;
        for _ in 0..3 {
            let mut monitor = Monitor::default();
            monitor.set_active(true);
            let weak = Arc::downgrade(monitor.current.as_ref().unwrap());
            let deadline = Instant::now() + Duration::from_secs(4);
            let status = loop {
                let tally = monitor.current.as_ref().unwrap().lock().unwrap();
                if tally.started.is_some() { break Status::Ready; }
                if tally.status != Status::Collecting { break tally.status; }
                drop(tally);
                assert!(Instant::now() < deadline);
                sleep(Duration::from_millis(10));
            };
            if status == Status::Ready {
                sleep(Duration::from_millis(1600));
                let tally = monitor.current.as_ref().unwrap().lock().unwrap();
                assert!(tally.started.is_some());
                println!("Live TCP/UDP process buckets: {}", tally.counts.len());
            }
            println!("Network trace: {status:?}");
            monitor.shutdown();
            assert!(monitor.worker.is_none());
            assert!(monitor.control.lock().unwrap().reader.is_none());
            assert!(weak.upgrade().is_none());
        }
    }
}
