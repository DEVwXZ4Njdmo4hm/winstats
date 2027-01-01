//! Local TCP/UDP accounting for the network popup, optionally kept warm.
//! Only the event's PID, byte count and time are consumed. No packet contents,
//! addresses or trace files are retained, and this code never opens a socket.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{ERROR_ACCESS_DENIED, ERROR_PRIVILEGE_NOT_HELD, ERROR_SUCCESS, GetLastError, WIN32_ERROR};
use windows::Win32::System::Diagnostics::Etw::*;
use windows::core::{GUID, PCWSTR, PWSTR};
use super::processes::RANK_SAMPLES;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Status {
    #[default]
    Collecting,
    Ready,
    AccessDenied,
    Unavailable,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum Mode {
    #[default]
    Off,
    Background,
    Visible,
}

impl Mode {
    pub(super) fn select(visible: bool, background: bool) -> Self {
        if visible { Self::Visible } else if background { Self::Background } else { Self::Off }
    }

    fn interval(self, proc_ms: u32) -> Duration {
        let ms = u64::from(proc_ms.max(250));
        Duration::from_millis(if self == Self::Background { (3 * ms).max(2000) } else { ms })
    }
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

// A busy ETW buffer can arrive early. Give sparse traffic one automatic
// flush (one second) plus some scheduling slack before showing an empty list.
const FIRST_TRAFFIC: Duration = Duration::from_millis(500);
const FIRST_IDLE: Duration = Duration::from_millis(1250);

enum Sample {
    Pending(Status),
    Preview(Duration, Counts),
    Interval(Duration, Counts),
}

#[derive(Default)]
struct Tally {
    status: Status,
    started: Option<Instant>,
    counts: Counts,
    // Keep just the latest sample for a quick reopen. Never cache process
    // names or handles here, and resolve live identities only on opening.
    recent: Option<(Duration, Counts)>,
    // A cached result may be displayed before the new bucket's first ETW flush.
    waiting_for_flush: bool,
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

    /// Alternate two maps so the ETW callback need not rebuild the hash table
    /// every interval. Let an unusually large allocation go after a burst.
    fn rotate(&mut self, now: Instant) -> Counts {
        let mut next = self.recent.take().map(|(_, counts)| counts).unwrap_or_default();
        if next.capacity() > self.counts.len().max(64) * 4 {
            next = Counts::new();
        } else {
            next.clear();
        }
        self.started = Some(now);
        self.waiting_for_flush = false;
        std::mem::replace(&mut self.counts, next)
    }

    fn roll_background(&mut self, now: Instant, interval: Duration) {
        let Some(start) = self.started else { return };
        let elapsed = now.saturating_duration_since(start);
        if elapsed < interval {
            return;
        }
        let counts = self.rotate(now);
        self.recent = (!std::mem::take(&mut self.lost)).then_some((elapsed, counts));
    }

    /// A partially filled background bucket may be useful for the first
    /// preview, but the first ranked interval must start at the moment of open.
    fn begin_foreground(&mut self, now: Instant) {
        let Some(start) = self.started else { return };
        let elapsed = now.saturating_duration_since(start);
        let minimum = if self.counts.is_empty() { FIRST_IDLE } else { FIRST_TRAFFIC };
        if elapsed >= minimum {
            let counts = self.rotate(now);
            self.recent = Some((elapsed, counts));
        } else {
            self.counts.clear();
            self.started = Some(now);
            self.waiting_for_flush = false;
        }
    }

    fn sample(&mut self, now: Instant, interval: Duration) -> Sample {
        let Some(start) = self.started else { return Sample::Pending(self.status) };
        let elapsed = now.saturating_duration_since(start);
        let due = elapsed + Duration::from_millis(50) >= interval;
        if self.lost {
            self.started = Some(now);
            self.lost = false;
            self.waiting_for_flush = false;
            self.recent = None;
            self.counts.clear();
            self.status = Status::Unavailable;
            return Sample::Pending(self.status);
        }
        if self.status == Status::Collecting {
            let minimum = if self.counts.is_empty() { FIRST_IDLE } else { FIRST_TRAFFIC.min(interval) };
            if elapsed < minimum {
                // The current bucket just rolled over. Show the previous one
                // while this one fills, without counting any traffic twice.
                if let Some((duration, counts)) = &self.recent {
                    self.status = Status::Ready;
                    self.waiting_for_flush = self.counts.is_empty();
                    return Sample::Preview(*duration, counts.clone());
                }
                return Sample::Pending(self.status);
            }
            if !due {
                // Preview once, without consuming bytes or moving the normal
                // sampling baseline. Resolve process names outside the lock.
                self.status = Status::Ready;
                return Sample::Preview(elapsed, self.counts.clone());
            }
        } else if !due || (self.waiting_for_flush && self.counts.is_empty() && elapsed < FIRST_IDLE) {
            return Sample::Pending(self.status);
        }
        self.status = Status::Ready;
        Sample::Interval(elapsed, self.rotate(now))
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
            tally.recent = None;
        }
        let mut state = control.lock().unwrap();
        if state.wanted.is_none() || state.wants(&feed) {
            state.running = false;
            return;
        }
        // A quick reopen requested a fresh sample while the old session stopped.
    }
}

/// Only two prior rates are needed for a three-sample mean. Store no names
/// or process handles, and ask the next snapshot to revalidate quiet PIDs.
#[derive(Default)]
pub(super) struct History {
    samples: usize,
    rates: HashMap<(u32, i64), [(f64, f64); RANK_SAMPLES - 1]>,
}

impl History {
    pub(super) fn is_empty(&self) -> bool {
        self.rates.is_empty()
    }

    pub(super) fn contains(&self, key: (u32, i64)) -> bool {
        self.rates.contains_key(&key)
    }

    fn average(&mut self, rows: &mut [super::processes::ProcInfo]) {
        self.samples = (self.samples + 1).min(RANK_SAMPLES);
        let mut next = HashMap::with_capacity(rows.len());
        for p in rows {
            let key = p.identity();
            let raw = (p.net_rx, p.net_tx);
            let mut past = self.rates.get(&key).copied().unwrap_or_default();
            for (rx, tx) in past {
                p.net_rx += rx;
                p.net_tx += tx;
            }
            p.net_rx /= self.samples as f64;
            p.net_tx /= self.samples as f64;
            past.rotate_right(1);
            past[0] = raw;
            if past.iter().any(|&(rx, tx)| rx > 0.0 || tx > 0.0) {
                next.insert(key, past);
            }
        }
        self.rates = next;
    }
}

#[derive(Default)]
pub struct Monitor {
    mode: Mode,
    control: Arc<Mutex<Control>>,
    worker: Option<JoinHandle<()>>,
    current: Option<Feed>,
    history: History,
    rows: Vec<super::processes::ProcInfo>,
}

impl Monitor {
    pub(super) fn visible(&self) -> bool {
        self.mode == Mode::Visible
    }

    fn active(&self) -> bool {
        self.current.is_some()
    }

    /// Only transitions to and from Off change the ETW session.
    pub(super) fn set_mode(&mut self, mode: Mode) -> bool {
        if mode == self.mode {
            return false;
        }
        // A stopped session has no more callbacks. Retry on deliberate reopen,
        // never on a timer, for access denial, or for a live session with loss.
        if mode == Mode::Visible && self.current.as_ref().is_some_and(|feed| {
            let tally = feed.lock().unwrap();
            tally.status == Status::Unavailable && tally.started.is_none()
        }) {
            self.set_active(false);
        }
        let warm = self.mode == Mode::Background;
        self.mode = mode;
        self.set_active(mode != Mode::Off);
        self.history = History::default();
        self.rows.clear();
        if let Some(feed) = &self.current {
            let mut tally = feed.lock().unwrap();
            if mode == Mode::Background && tally.started.is_some() {
                tally.status = Status::Collecting;
            } else if warm && mode == Mode::Visible {
                tally.begin_foreground(Instant::now());
            }
        }
        true
    }

    /// A single window timer follows the current bucket, even when the main
    /// strip refreshes less often. A denied or failed session needs no timer.
    pub(super) fn next_delay_ms(&self, proc_ms: u32, shown: Status) -> Option<u32> {
        let feed = self.current.as_ref()?.lock().unwrap();
        if self.visible() && shown == Status::Collecting {
            return Some(100);
        }
        let interval = self.mode.interval(proc_ms);
        let elapsed = match feed.started {
            Some(start) => start.elapsed(),
            None if feed.status == Status::Collecting => Duration::ZERO,
            None if self.visible() && shown != feed.status => return Some(100),
            None => return None,
        };
        let target = if feed.waiting_for_flush && feed.counts.is_empty() && elapsed >= interval {
            interval.max(FIRST_IDLE)
        } else {
            interval
        };
        let ms = target.saturating_sub(elapsed).as_nanos().div_ceil(1_000_000);
        Some(ms.clamp(10, i32::MAX as u128) as u32)
    }

    pub(super) fn roll_background(&mut self, proc_ms: u32) {
        if self.mode == Mode::Background && let Some(feed) = &self.current {
            feed.lock().unwrap().roll_background(Instant::now(), self.mode.interval(proc_ms));
        }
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
        self.mode = Mode::Off;
        self.set_active(false);
        self.join();
    }

    fn set_active(&mut self, active: bool) {
        if active == self.active() {
            return;
        }
        self.history = History::default();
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

    /// Return whether the process table needs a repaint. Do not refresh charts
    /// or touch CPU/disk rate baselines on this timer.
    pub fn update(&mut self, interval_ms: u32, procs: &mut super::processes::Processes, data: &mut super::MetricsData) -> bool {
        let Some(feed) = &self.current else { return false };
        let interval = Mode::Visible.interval(interval_ms);
        let sample = feed.lock().unwrap().sample(Instant::now(), interval);
        let was_empty = data.top_net.is_empty();
        let old_status = data.net_process_status;
        let (elapsed, counts, complete) = match sample {
            Sample::Pending(status) => {
                if status == Status::Ready {
                    return false;
                }
                data.net_process_status = status;
                self.history = History::default();
                self.rows.clear();
                data.top_net.clear();
                return status != old_status || !was_empty;
            }
            Sample::Preview(elapsed, counts) => (elapsed, counts, false),
            Sample::Interval(elapsed, counts) => (elapsed, counts, true),
        };
        self.publish(counts, elapsed, complete, procs, data);
        data.net_process_status != old_status || !was_empty || !data.top_net.is_empty()
    }

    fn publish(
        &mut self, counts: Counts, elapsed: Duration, complete: bool,
        procs: &mut super::processes::Processes, data: &mut super::MetricsData,
    ) {
        match procs.network_rows(&counts, elapsed.as_secs_f64(), &self.history) {
            Some(mut rows) => {
                // Previews overlap a later interval or belong to an earlier
                // session. Only disjoint foreground intervals enter the mean.
                if complete {
                    self.history.average(&mut rows);
                }
                self.rows = rows;
                data.net_process_status = Status::Ready;
                self.filter(procs, data);
                // Move the resolved bucket back for quick close/reopen without
                // keeping any process names once the card closes. Dropping
                // the feed when background sampling is off drops this too.
                if complete && let Some(feed) = &self.current {
                    let mut tally = feed.lock().unwrap();
                    if tally.status == Status::Ready {
                        tally.recent = Some((elapsed, counts));
                    }
                }
            }
            None => {
                self.history = History::default();
                if let Some(feed) = &self.current {
                    feed.lock().unwrap().recent = None;
                }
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
    fn background_is_opt_in_and_uses_three_process_intervals_with_a_two_second_floor() {
        assert_eq!(Mode::select(false, false), Mode::Off);
        assert_eq!(Mode::select(false, true), Mode::Background);
        for background in [false, true] {
            assert_eq!(Mode::select(true, background), Mode::Visible);
        }
        for (ms, hidden) in [(500, 2000), (1000, 3000), (2000, 6000), (5000, 15000)] {
            assert_eq!(Mode::Background.interval(ms), Duration::from_millis(hidden));
            assert_eq!(Mode::Visible.interval(ms), Duration::from_millis(u64::from(ms)));
        }
        assert_eq!(Mode::Background.interval(u32::MAX).as_millis(), 3 * u128::from(u32::MAX));
    }

    #[test]
    fn only_the_last_complete_background_interval_is_kept_and_loss_invalidates_it() {
        let start = Instant::now();
        let interval = Mode::Background.interval(1000);
        let mut tally = Tally { started: Some(start), ..Tally::default() };
        let traffic = Traffic { rx: 100, first: 1, ..Traffic::default() };
        tally.add(1, traffic);
        tally.roll_background(start + Duration::from_millis(2999), interval);
        assert!(tally.recent.is_none());
        tally.roll_background(start + interval, interval);
        assert!(tally.counts.is_empty());
        tally.add(2, traffic);
        tally.roll_background(start + 2 * interval, interval);
        let (duration, counts) = tally.recent.as_ref().unwrap();
        assert_eq!(*duration, interval);
        assert_eq!(counts.len(), 1);
        assert_eq!(counts[&2].rx, 100);
        tally.lost = true;
        tally.roll_background(start + 3 * interval, interval);
        assert!(tally.recent.is_none());
    }

    #[test]
    fn warm_open_reuses_the_session_and_immediately_resolves_the_last_bucket() {
        let feed = Feed::default();
        let mut monitor = Monitor::default();
        monitor.current = Some(feed.clone());
        let mut procs = Processes::new(1, 5);
        let mut data = MetricsData { top_n: 5, ..Default::default() };
        assert!(monitor.set_mode(Mode::Background));
        assert!(!monitor.visible());
        let pid = std::process::id();
        feed.lock().unwrap().started = Some(Instant::now() - Duration::from_secs(3));
        emit(&feed, TcpIpGuid, 10, 2, pid, 6000, 8);
        monitor.roll_background(1000);
        assert!(monitor.rows.is_empty());
        assert!(monitor.set_mode(Mode::Visible));
        assert!(Arc::ptr_eq(&feed, monitor.current.as_ref().unwrap()));
        monitor.update(1000, &mut procs, &mut data);
        assert_eq!(data.net_process_status, Status::Ready);
        assert_eq!(monitor.history.samples, 0);
        assert_eq!(data.top_net[0].pid, pid);
        assert!((0.0..=2000.0).contains(&data.top_net[0].net_tx));
        assert!(monitor.next_delay_ms(1000, Status::Ready).unwrap() <= 1000);
        // The first normal sample must not count the background traffic a second time.
        feed.lock().unwrap().started = Some(Instant::now() - Duration::from_secs(1));
        emit(&feed, UdpIpGuid, 11, 2, pid, 8000, 8);
        monitor.update(1000, &mut procs, &mut data);
        assert_eq!(data.top_net[0].net_tx, 0.0);
        assert!(data.top_net[0].net_rx > 0.0);
        assert_eq!(monitor.history.samples, 1);
        assert!(monitor.set_mode(Mode::Background));
        assert_eq!(monitor.history.samples, 0);
        assert!(monitor.history.is_empty());
        assert!(monitor.rows.is_empty());
        assert!(Arc::ptr_eq(&feed, monitor.current.as_ref().unwrap()));
        // Simulate a quick reopen before the first full background interval.
        monitor.set_mode(Mode::Visible);
        data.top_net.clear();
        data.net_process_status = Status::Collecting;
        monitor.update(1000, &mut procs, &mut data);
        assert_eq!(data.net_process_status, Status::Ready);
        assert_eq!(data.top_net[0].pid, pid);
        assert!(data.top_net[0].net_rx > 0.0);
        assert!(monitor.set_mode(Mode::Off));
        assert!(monitor.next_delay_ms(1000, Status::Collecting).is_none());
        assert!(monitor.current.is_none());
    }

    #[test]
    fn an_open_background_bucket_is_previewed_but_not_part_of_the_first_interval() {
        let start = Instant::now();
        let mut tally = Tally { started: Some(start), ..Tally::default() };
        tally.add(1, Traffic { tx: 500, first: 1, ..Traffic::default() });
        let open = start + Duration::from_secs(2);
        tally.begin_foreground(open);
        let interval = Duration::from_secs(1);
        let Sample::Preview(elapsed, counts) = tally.sample(open, interval) else { panic!("no warm preview") };
        assert_eq!(elapsed, open - start);
        assert_eq!(counts[&1].tx, 500);
        tally.add(1, Traffic { rx: 100, first: 2, ..Traffic::default() });
        let Sample::Interval(elapsed, counts) = tally.sample(open + interval, interval) else { panic!("no interval") };
        assert_eq!(elapsed, interval);
        assert_eq!((counts[&1].rx, counts[&1].tx), (100, 0));
    }

    #[test]
    fn denied_background_session_stops_timer_and_keeps_permission_hint_on_open() {
        let mut monitor = Monitor::default();
        monitor.current = Some(Feed::default());
        monitor.set_mode(Mode::Background);
        monitor.current.as_ref().unwrap().lock().unwrap().status = Status::AccessDenied;
        assert_eq!(monitor.next_delay_ms(1000, Status::Collecting), None);
        monitor.set_mode(Mode::Visible);
        let mut data = MetricsData::default();
        monitor.update(1000, &mut Processes::new(1, 5), &mut data);
        assert_eq!(data.net_process_status, Status::AccessDenied);
        assert_eq!(monitor.next_delay_ms(1000, data.net_process_status), None);
    }

    #[test]
    fn reopening_retries_only_a_terminated_unavailable_session() {
        for (status, live, retry) in [
            (Status::Unavailable, false, true),
            (Status::Unavailable, true, false),
            (Status::AccessDenied, false, false),
            (Status::Collecting, false, false),
        ] {
            let mut monitor = Monitor::default();
            let feed = Feed::default();
            monitor.current = Some(feed.clone());
            // A simulated worker accepts the request, without starting an OS trace.
            monitor.control.lock().unwrap().running = true;
            monitor.set_mode(Mode::Background);
            {
                let mut tally = feed.lock().unwrap();
                tally.status = status;
                tally.started = live.then(Instant::now);
            }
            monitor.set_mode(Mode::Visible);
            let current = monitor.current.as_ref().unwrap();
            assert_eq!(!Arc::ptr_eq(current, &feed), retry);
            if retry {
                assert!(monitor.control.lock().unwrap().wants(current));
                assert_eq!(current.lock().unwrap().status, Status::Collecting);
            }
            assert!(!monitor.set_mode(Mode::Visible));
        }
    }

    #[test]
    fn cached_traffic_survives_an_early_empty_refresh_then_goes_idle() {
        let start = Instant::now();
        let interval = Duration::from_secs(1);
        let previous = Counts::from([(1, Traffic { rx: 100, ..Traffic::default() })]);
        let mut tally = Tally {
            started: Some(start),
            recent: Some((3 * interval, previous)),
            ..Tally::default()
        };
        let at = |ms| start + Duration::from_millis(ms);
        assert!(matches!(tally.sample(at(1100), interval), Sample::Preview(..)));
        assert!(matches!(tally.sample(at(1110), interval), Sample::Pending(Status::Ready)));
        assert!(matches!(tally.sample(at(1250), interval), Sample::Interval(_, counts) if counts.is_empty()));
        assert!(matches!(tally.sample(at(2250), interval), Sample::Interval(..)));
    }

    #[test]
    fn steady_background_traffic_reuses_two_buffers_without_carrying_over_bytes() {
        let start = Instant::now();
        let interval = Mode::Background.interval(1000);
        let mut tally = Tally { started: Some(start), ..Tally::default() };
        for round in 1..=64 {
            if round > 2 {
                assert!(tally.counts.capacity() >= 16);
            }
            assert!(tally.counts.is_empty());
            for pid in 1..=16 {
                tally.add(pid, Traffic { tx: 42, ..Traffic::default() });
            }
            tally.roll_background(start + round * interval, interval);
            assert_eq!(tally.recent.as_ref().unwrap().1[&1].tx, 42);
        }
    }

    #[test]
    fn unchanged_network_samples_do_not_request_repaints() {
        let mut monitor = Monitor::default();
        let feed = Feed::default();
        monitor.current = Some(feed.clone());
        let mut data = MetricsData::default();
        let mut procs = Processes::new(1, 5);
        assert!(!monitor.update(1000, &mut procs, &mut data));
        feed.lock().unwrap().started = Some(Instant::now() - FIRST_IDLE);
        assert!(monitor.update(1000, &mut procs, &mut data));
        assert_eq!(data.net_process_status, Status::Ready);
        assert!(!monitor.update(1000, &mut procs, &mut data));
        feed.lock().unwrap().started = Some(Instant::now() - FIRST_IDLE);
        assert!(!monitor.update(1000, &mut procs, &mut data));
    }

    #[test]
    fn preview_shows_traffic_once_without_resetting_the_process_interval() {
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        for ms in [1000, 2000, 5000] {
            let interval = Duration::from_millis(ms);
            let mut tally = Tally { started: Some(start), ..Tally::default() };
            tally.add(42, Traffic { tx: 512, first: 1, ..Traffic::default() });
            assert!(matches!(tally.sample(at(499), interval), Sample::Pending(Status::Collecting)));
            let Sample::Preview(elapsed, first) = tally.sample(at(500), interval) else { panic!("no preview") };
            assert_eq!(elapsed, Duration::from_millis(500));
            assert_eq!(first[&42].tx, 512);
            assert_eq!(tally.started, Some(start));
            tally.add(42, Traffic { tx: 256, first: 2, ..Traffic::default() });
            assert!(matches!(tally.sample(at(ms - 100), interval), Sample::Pending(Status::Ready)));
            let Sample::Interval(elapsed, full) = tally.sample(at(ms), interval) else { panic!("no regular sample") };
            assert_eq!(elapsed, interval);
            assert_eq!(full[&42].tx, 768);
            assert!(tally.counts.is_empty());
        }
    }

    #[test]
    fn initial_wait_distinguishes_sparse_traffic_from_idle_and_event_loss() {
        let start = Instant::now();
        let interval = Duration::from_secs(2);
        let mut tally = Tally { started: Some(start), ..Tally::default() };
        assert!(matches!(tally.sample(start + Duration::from_secs(1), interval), Sample::Pending(Status::Collecting)));
        tally.add(42, Traffic { rx: 100, first: 1, ..Traffic::default() });
        assert!(matches!(tally.sample(start + Duration::from_millis(1100), interval), Sample::Preview(..)));

        let mut idle = Tally { started: Some(start), ..Tally::default() };
        assert!(matches!(idle.sample(start + FIRST_IDLE, interval), Sample::Preview(_, counts) if counts.is_empty()));
        let mut lost = Tally { started: Some(start), lost: true, ..Tally::default() };
        lost.add(42, Traffic { rx: 1, first: 1, ..Traffic::default() });
        assert!(matches!(lost.sample(start + FIRST_TRAFFIC, interval), Sample::Pending(Status::Unavailable)));
        assert!(lost.counts.is_empty());
    }

    #[test]
    fn a_sparse_burst_decays_over_three_half_second_samples() {
        let feed = Feed::default();
        let mut monitor = Monitor::default();
        monitor.current = Some(feed.clone());
        let mut procs = Processes::new(1, 5);
        let mut data = MetricsData { top_n: 5, ..Default::default() };
        emit(&feed, TcpIpGuid, 10, 2, std::process::id(), 4096, 8);
        let mut initial = 0.0;
        for (elapsed, divisor) in [(1050, 1), (500, 2), (500, 3), (500, 0)] {
            feed.lock().unwrap().started = Some(Instant::now() - Duration::from_millis(elapsed));
            assert!(monitor.update(500, &mut procs, &mut data));
            assert_eq!(data.net_process_status, Status::Ready);
            if divisor == 0 {
                assert!(data.top_net.is_empty());
                assert!(monitor.history.is_empty());
            } else {
                let tx = data.top_net[0].net_tx;
                if divisor == 1 {
                    assert!(tx > 0.0);
                    initial = tx;
                }
                assert_eq!(tx, initial / f64::from(divisor));
            }
        }
    }

    #[test]
    fn averages_independent_rates_before_ranking_without_recounting_the_preview() {
        let feed = Feed::default();
        let mut monitor = Monitor::default();
        monitor.current = Some(feed.clone());
        let mut procs = Processes::new(1, 5);
        let mut data = MetricsData { top_n: 5, ..Default::default() };
        let pid = std::process::id();
        let sample = |rx, tx| Counts::from([(pid, Traffic { rx, tx, first: i64::MAX })]);
        feed.lock().unwrap().status = Status::Ready;
        monitor.publish(sample(10, 0), FIRST_TRAFFIC, false, &mut procs, &mut data);
        assert_eq!(data.top_net[0].net_rx, 20.0);
        assert_eq!(monitor.history.samples, 0);
        assert!(feed.lock().unwrap().recent.is_none());
        for (seconds, rx, tx, expected) in [
            (2, 60, 0, (30.0, 0.0)),
            (1, 0, 90, (15.0, 45.0)),
            (4, 240, 0, (30.0, 30.0)),
            (2, 60, 60, (30.0, 40.0)),
        ] {
            let duration = Duration::from_secs(seconds);
            monitor.publish(sample(rx, tx), duration, true, &mut procs, &mut data);
            let p = &data.top_net[0];
            assert_eq!((p.net_rx, p.net_tx), expected);
            let tally = feed.lock().unwrap();
            let (elapsed, raw) = tally.recent.as_ref().unwrap();
            assert_eq!((*elapsed, raw[&pid].rx, raw[&pid].tx), (duration, rx, tx));
        }
    }

    #[test]
    fn rankings_keep_unranked_rates_but_drop_exited_and_reused_processes() {
        let mut history = History::default();
        let row = |pid, create_time, tx| ProcInfo {
            pid, create_time, name: format!("app{pid}"), net_tx: tx, ..Default::default()
        };
        let mut first = [row(1, 1, 12.0), row(2, 2, 9.0), row(3, 3, 6.0)];
        history.average(&mut first);
        assert_eq!(ranked(&first, true, true, 1)[0].pid, 1);
        let mut next = [row(1, 5, 6.0), row(2, 2, 0.0)];
        history.average(&mut next);
        assert_eq!(next[0].net_tx, 3.0);
        assert_eq!(ranked(&next, true, true, 1)[0].pid, 2);
        assert!(!history.contains((1, 1)));
        assert!(!history.contains((3, 3)));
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
        assert!(procs.network_rows(&stale, 1.0, &monitor.history).unwrap().is_empty());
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
            monitor.history.average(&mut [ProcInfo { pid: 1, create_time: 2, net_rx: 42.0, ..Default::default() }]);
            feed.lock().unwrap().status = failure(error);
            monitor.update(5000, &mut procs, &mut data);
            assert_eq!(data.net_process_status, Status::AccessDenied);
            assert!(data.top_net.is_empty());
            assert!(monitor.history.is_empty());
            assert_eq!(monitor.history.samples, 0);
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
    #[ignore = "times local process snapshots with simulated traffic, without starting ETW"]
    fn process_list_timing() {
        let mut procs = Processes::new(1, 5);
        assert!(procs.update());
        let traffic = Traffic { rx: 100, tx: 200, first: i64::MAX };
        let counts: Counts = procs.names.keys().take(5).map(|&pid| (pid, traffic)).collect();
        let mut net = Processes::new(1, 5);
        let mut monitor = Monitor::default();
        let mut data = MetricsData { top_n: 5, ..Default::default() };
        let mut regular = Vec::new();
        let mut network = Vec::new();
        for i in 0..69 {
            let start = Instant::now();
            assert!(procs.update());
            let snapshot = start.elapsed();
            let start = Instant::now();
            monitor.publish(counts.clone(), FIRST_TRAFFIC, true, &mut net, &mut data);
            let resolve = start.elapsed();
            assert_eq!(data.net_process_status, Status::Ready);
            if i >= 4 {
                regular.push(snapshot);
                network.push(resolve);
            }
        }
        regular.sort_unstable();
        network.sort_unstable();
        println!("{} processes, {} simulated active PIDs, 65 samples", procs.names.len(), counts.len());
        println!("CPU/MEM/DSK median {:?}, NET median {:?}", regular[32], network[32]);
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
