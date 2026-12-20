//! The numbers in the status line: data sent to the terminal, memory,
//! processor and the time the last frame took.
//!
//! They must not cost what they measure. The meter takes a sample once a
//! second only while something is happening, and stops after the numbers have
//! stood still for two samples, so an idle kiss still sleeps.

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

/// Bytes written to the terminal since the start (see `tty::write_all`).
static SENT: AtomicU64 = AtomicU64::new(0);

pub fn count_sent(bytes: usize) {
    SENT.fetch_add(bytes as u64, Ordering::Relaxed);
}

pub fn sent() -> u64 {
    SENT.load(Ordering::Relaxed)
}

/// Time between samples.
const PERIOD: Duration = Duration::from_secs(1);
/// Samples without a change after which the meter stops until something happens.
const QUIET_SAMPLES: u8 = 2;

/// Memory in use and processor time spent so far.
#[derive(Clone, Copy, Default, Debug, PartialEq)]
pub struct Usage {
    pub memory: u64,
    pub cpu_seconds: f64,
}

impl Usage {
    fn plus(self, other: Usage) -> Usage {
        Usage { memory: self.memory + other.memory, cpu_seconds: self.cpu_seconds + other.cpu_seconds }
    }
}

/// What a process is using now. `None` if it cannot be read (it is gone, or
/// this system has no way to ask).
#[cfg(target_os = "linux")]
pub fn process_usage(pid: u32) -> Option<Usage> {
    // /proc/PID/stat: "pid (name) state ..."; the name may contain anything,
    // so count fields from the last ")". utime, stime and rss are fields 14,
    // 15 and 24 of the whole line.
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let fields: Vec<&str> = stat.rsplit_once(')')?.1.split_whitespace().collect();
    let field = |number: usize| fields.get(number - 3)?.parse::<u64>().ok();
    let ticks_per_second = unsafe { libc::sysconf(libc::_SC_CLK_TCK) }.max(1) as f64;
    let page = unsafe { libc::sysconf(libc::_SC_PAGESIZE) }.max(1) as u64;
    Some(Usage {
        memory: field(24)? * page,
        cpu_seconds: (field(14)? + field(15)?) as f64 / ticks_per_second,
    })
}

#[cfg(target_os = "macos")]
pub fn process_usage(pid: u32) -> Option<Usage> {
    let mut info: libc::proc_taskinfo = unsafe { std::mem::zeroed() };
    let size = std::mem::size_of::<libc::proc_taskinfo>() as libc::c_int;
    let got = unsafe {
        libc::proc_pidinfo(pid as libc::c_int, libc::PROC_PIDTASKINFO, 0, (&raw mut info).cast(), size)
    };
    if got != size {
        return None;
    }
    // The times are in the machine's own clock units, not nanoseconds.
    #[repr(C)]
    struct Timebase {
        numer: u32,
        denom: u32,
    }
    unsafe extern "C" {
        fn mach_timebase_info(info: *mut Timebase) -> libc::c_int;
    }
    let mut timebase = Timebase { numer: 0, denom: 0 };
    unsafe { mach_timebase_info(&mut timebase) };
    let to_seconds = if timebase.denom == 0 { 1e-9 } else { timebase.numer as f64 / timebase.denom as f64 * 1e-9 };
    Some(Usage {
        memory: info.pti_resident_size,
        cpu_seconds: (info.pti_total_user + info.pti_total_system) as f64 * to_seconds,
    })
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub fn process_usage(_pid: u32) -> Option<Usage> {
    None
}

/// kiss itself plus the full engine's helper, when one is running.
pub fn usage_now(helper: Option<u32>) -> Usage {
    let own = process_usage(std::process::id()).unwrap_or_default();
    own.plus(helper.and_then(process_usage).unwrap_or_default())
}

/// The status line's numbers, sampled about once a second while kiss is busy.
pub struct Meter {
    armed: bool,
    quiet: u8,
    at: Instant,
    sent: u64,
    /// Bytes since the last sample that were this meter's own redraws.
    own: u64,
    cpu_seconds: f64,
    rate: f64,
    cpu: f64,
    memory: u64,
    frame: Option<Duration>,
    /// Long and short form, as the status line shows them.
    text: [String; 2],
    /// Everything shown but the running total, to tell a real change from
    /// the total creeping up by the cost of showing it.
    rest: String,
}

impl Meter {
    pub fn new(now: Instant, sent: u64, usage: Usage) -> Meter {
        let mut meter = Meter {
            armed: true,
            quiet: 0,
            at: now,
            sent,
            own: 0,
            cpu_seconds: usage.cpu_seconds,
            rate: 0.0,
            cpu: 0.0,
            memory: usage.memory,
            frame: None,
            text: [String::new(), String::new()],
            rest: String::new(),
        };
        (meter.text, meter.rest) = meter.format(sent);
        meter
    }

    /// The status line was redrawn only to show new numbers, at this cost.
    /// That is not traffic of the page, and must not call for another redraw.
    pub fn own_redraw(&mut self, bytes: usize) {
        self.own += bytes as u64;
    }

    /// A page was drawn, and it took this long.
    pub fn frame(&mut self, took: Duration) {
        self.frame = Some(took);
    }

    /// Something happened: keep (or start) sampling.
    pub fn touch(&mut self, now: Instant, sent: u64, usage: impl FnOnce() -> Usage) {
        self.quiet = 0;
        if !self.armed {
            // Rates are measured from here, not over the time spent asleep.
            self.armed = true;
            self.at = now;
            self.sent = sent;
            self.own = 0;
            self.cpu_seconds = usage().cpu_seconds;
        }
    }

    /// When the next sample should be taken, if the meter is running.
    pub fn due(&self) -> Option<Instant> {
        self.armed.then(|| self.at + PERIOD)
    }

    /// Take a sample. Returns true if what the status line shows has changed.
    pub fn sample(&mut self, now: Instant, sent: u64, usage: Usage) -> bool {
        let seconds = now.saturating_duration_since(self.at).as_secs_f64().max(0.001);
        let traffic = sent.saturating_sub(self.sent).saturating_sub(self.own);
        self.rate = traffic as f64 / seconds;
        self.cpu = ((usage.cpu_seconds - self.cpu_seconds) / seconds * 100.0).max(0.0);
        self.memory = usage.memory;
        self.at = now;
        self.sent = sent;
        self.own = 0;
        self.cpu_seconds = usage.cpu_seconds;

        let (text, rest) = self.format(sent);
        // With no traffic, a larger total is only the meter's own redraws:
        // it is shown with the next real change.
        let changed = rest != self.rest || (traffic > 0 && text != self.text);
        if changed {
            self.text = text;
            self.rest = rest;
            self.quiet = 0;
        } else {
            self.quiet += 1;
            if self.quiet >= QUIET_SAMPLES {
                self.armed = false;
            }
        }
        changed
    }

    /// The numbers as text: with labels, and a short form for narrow terminals.
    pub fn text(&self) -> [&str; 2] {
        [&self.text[0], &self.text[1]]
    }

    /// The two forms of the text, and the part of it that is not the total.
    fn format(&self, sent: u64) -> ([String; 2], String) {
        let total = size(sent);
        let rate = format!("{}/s", size(self.rate.round() as u64));
        // Whole megabytes: memory wobbles, and a wobbling digit is a redraw.
        let mb = self.memory as f64 / 1e6;
        let memory = if mb < 999.5 { format!("{mb:.0} MB") } else { format!("{:.1} GB", mb / 1000.0) };
        let cpu = format!("{:.0}%", self.cpu);
        let frame = match self.frame {
            None => "–".to_string(),
            Some(took) if took.as_secs_f64() < 0.00995 => format!("{:.1} ms", took.as_secs_f64() * 1000.0),
            Some(took) => format!("{:.0} ms", took.as_secs_f64() * 1000.0),
        };
        let rest = format!("{rate}  {memory}  {cpu}  {frame}");
        let text = [
            format!("sent {total} ({rate})  mem {memory}  cpu {cpu}  frame {frame}"),
            format!("↑{total} {rest}"),
        ];
        (text, rest)
    }
}

/// A byte count for people: whole kB, then MB, then GB (1 kB = 1000 bytes,
/// as terminals and file managers count).
pub fn size(bytes: u64) -> String {
    let kb = bytes as f64 / 1000.0;
    if kb < 999.5 {
        format!("{kb:.0} kB")
    } else if kb < 99_950.0 {
        format!("{:.1} MB", kb / 1000.0)
    } else if kb < 999_500.0 {
        format!("{:.0} MB", kb / 1000.0)
    } else {
        format!("{:.1} GB", kb / 1_000_000.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes_read_naturally() {
        assert_eq!(size(0), "0 kB");
        assert_eq!(size(6_300), "6 kB");
        assert_eq!(size(999_499), "999 kB");
        assert_eq!(size(999_500), "1.0 MB");
        assert_eq!(size(3_440_000), "3.4 MB");
        assert_eq!(size(180_000_000), "180 MB");
        assert_eq!(size(1_250_000_000), "1.2 GB");
    }

    #[test]
    fn this_process_can_be_measured() {
        let before = process_usage(std::process::id()).expect("usage of this process");
        assert!(before.memory > 1_000_000, "{before:?}");

        // Spend processor time and compare with what the system reports
        // through its portable interface.
        let rusage = || {
            let mut r: libc::rusage = unsafe { std::mem::zeroed() };
            unsafe { libc::getrusage(libc::RUSAGE_SELF, &mut r) };
            let seconds = |t: libc::timeval| t.tv_sec as f64 + t.tv_usec as f64 / 1e6;
            seconds(r.ru_utime) + seconds(r.ru_stime)
        };
        let reference = rusage();
        let start = Instant::now();
        let mut x = 0u64;
        while start.elapsed() < Duration::from_millis(300) {
            x = std::hint::black_box(x.wrapping_mul(6364136223846793005).wrapping_add(1));
        }
        let spent = process_usage(std::process::id()).unwrap().cpu_seconds - before.cpu_seconds;
        let expected = rusage() - reference;
        assert!(expected > 0.2, "the loop did not run: {expected}");
        assert!((spent - expected).abs() < expected * 0.25 + 0.05, "measured {spent}, expected {expected}");
    }

    #[test]
    fn a_process_that_does_not_exist_gives_nothing() {
        assert_eq!(process_usage(0x3fff_fff0), None);
    }

    #[test]
    fn rates_are_per_second_and_the_meter_stops_when_idle() {
        let t0 = Instant::now();
        let second = Duration::from_secs(1);
        let mut meter = Meter::new(t0, 0, Usage { memory: 30_000_000, cpu_seconds: 1.0 });
        assert_eq!(meter.text()[0], "sent 0 kB (0 kB/s)  mem 30 MB  cpu 0%  frame –");
        assert_eq!(meter.due(), Some(t0 + second));

        // Two seconds in which 24 kB went out and half a second of processor was used.
        meter.frame(Duration::from_micros(14_200));
        assert!(meter.sample(t0 + 2 * second, 24_000, Usage { memory: 38_400_000, cpu_seconds: 1.5 }));
        assert_eq!(meter.text()[0], "sent 24 kB (12 kB/s)  mem 38 MB  cpu 25%  frame 14 ms");
        assert_eq!(meter.text()[1], "↑24 kB 12 kB/s  38 MB  25%  14 ms");

        // Then nothing: the rates fall to zero, and after two samples that
        // change nothing the meter stops asking to be woken.
        let idle = Usage { memory: 38_400_000, cpu_seconds: 1.5 };
        assert!(meter.sample(t0 + 3 * second, 24_000, idle));
        assert_eq!(meter.text()[0], "sent 24 kB (0 kB/s)  mem 38 MB  cpu 0%  frame 14 ms");
        assert!(!meter.sample(t0 + 4 * second, 24_000, idle));
        assert!(meter.due().is_some());
        assert!(!meter.sample(t0 + 5 * second, 24_000, idle));
        assert_eq!(meter.due(), None);

        // After a long sleep, activity is measured from when it resumed.
        let later = t0 + 600 * second;
        meter.touch(later, 24_300, || Usage { memory: 38_400_000, cpu_seconds: 1.6 });
        assert_eq!(meter.due(), Some(later + second));
        meter.frame(Duration::from_micros(800));
        assert!(meter.sample(later + second, 2_024_300, Usage { memory: 41_000_000, cpu_seconds: 2.1 }));
        assert_eq!(meter.text()[0], "sent 2.0 MB (2.0 MB/s)  mem 41 MB  cpu 50%  frame 0.8 ms");
    }

    #[test]
    fn a_status_line_redraw_alone_is_not_traffic() {
        let t0 = Instant::now();
        let second = Duration::from_secs(1);
        let usage = Usage { memory: 30_000_000, cpu_seconds: 1.0 };
        let mut meter = Meter::new(t0, 0, usage);
        // Redrawing the bars of a wide terminal costs more than half a
        // kilobyte: counted as traffic it would show as 1 kB/s, be redrawn,
        // and keep kiss awake for ever.
        meter.own_redraw(700);
        assert!(!meter.sample(t0 + second, 700, usage));
        meter.own_redraw(700);
        assert!(!meter.sample(t0 + 2 * second, 1400, usage));
        assert_eq!(meter.due(), None);
        assert_eq!(meter.text()[0], "sent 0 kB (0 kB/s)  mem 30 MB  cpu 0%  frame –");

        // The total itself is not falsified: it shows with the next real change.
        let later = t0 + 10 * second;
        meter.touch(later, 1400, || usage);
        assert!(meter.sample(later + second, 9400, usage));
        assert_eq!(meter.text()[0], "sent 9 kB (8 kB/s)  mem 30 MB  cpu 0%  frame –");
    }
}
