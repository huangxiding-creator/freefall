//! The command line both client binaries share.
//!
//! ```text
//! freefall-windows --fake [--brain ws://127.0.0.1:8765/v1/session] [--text "..."]
//!                  [--mode dry-run|background|drive] [--private NAME] [--seconds N]
//! ```
//!
//! Dry-run is the default. `--fake` uses the fake backends (fixture frame,
//! scripted accessibility tree, input recorder): nothing on this machine is
//! captured or touched. Without `--fake` the OS backends are used once they
//! exist. A headless client denies every confirmation.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use crate::backend::Backends;
use crate::fakes;
use crate::privacy::{CaptureScope, TargetBinding, private_display};
use crate::protocol::{BrainEvent, DEFAULT_BRAIN_URL, Mode};
use crate::safety::ConfirmPolicy;
use crate::session::{Client, ClientConfig, UserMonitor};
use crate::transport::{Transport, WsTransport};

#[derive(Debug, Clone, PartialEq)]
pub struct Args {
    pub brain: String,
    pub text: Option<String>,
    pub mode: Mode,
    pub private: Option<String>,
    pub fake: bool,
    pub seconds: u64,
    /// Stay connected without a planner task, for a planner outside the brain
    /// (AI-Station addition, 2026-12-18): see [`hold`].
    pub hold: bool,
    /// The user's explicit consent to drive mode, for a planner outside the
    /// brain (AI-Station addition, 2026-12-18). The station's wrapper passes it
    /// only on the user's explicit order for one run, after writing its ledger.
    pub drive_consent: bool,
    /// Answer the brain's confirmation requests with approval (AI-Station
    /// addition, 2026-12-18). The station's gate takes the app's place in
    /// deciding who confirms; without this flag every confirmation is denied,
    /// as before. Needs [`Args::drive_consent`].
    pub approve_confirms: bool,
}

pub fn parse_args(args: &[String]) -> Result<Args, String> {
    let mut a = Args {
        brain: DEFAULT_BRAIN_URL.into(),
        text: None,
        mode: Mode::DryRun,
        private: None,
        fake: false,
        seconds: 30,
        hold: false,
        drive_consent: false,
        approve_confirms: false,
    };
    let mut it = args.iter();
    while let Some(flag) = it.next() {
        let mut value = || it.next().cloned().ok_or(format!("{flag} needs a value"));
        match flag.as_str() {
            "--brain" => a.brain = value()?,
            "--text" => a.text = Some(value()?),
            "--mode" => a.mode = Mode::parse(&value()?).ok_or("mode is dry-run, background, guide or drive")?,
            "--private" => a.private = Some(value()?),
            "--seconds" => a.seconds = value()?.parse().map_err(|_| "seconds must be a number")?,
            "--fake" => a.fake = true,
            "--hold" => a.hold = true,
            "--consent-drive" => a.drive_consent = true,
            "--approve-confirms" => a.approve_confirms = true,
            "--help" | "-h" => return Err(USAGE.into()),
            other => return Err(format!("unknown argument {other}\n{USAGE}")),
        }
    }
    // Upstream: drive stays refused until (1) a consent flow exists and
    // (2) the drive fixes from the #55 review have run on a real Windows
    // desktop: held keys left out of the modifier guard and released on Esc
    // twice, takeover, a cut-short SendInput and exit (plan::Held,
    // Input::release_all, Client's Drop); takeover firing while a batch runs
    // (Client::poll_user before every command); drive points and keys
    // refused outside the target in Private mode (keys::require_on_target).
    // All are built and tested with fakes; none has run on Windows yet.
    // AI-Station (2026-12-18): (1) is this flag, passed by the station's
    // wrapper only on the user's explicit order for one run. Without it,
    // drive is refused as before.
    if a.mode == Mode::Drive && !a.drive_consent {
        return Err("drive mode needs --consent-drive: the user's explicit consent for this run".into());
    }
    if a.drive_consent && a.mode != Mode::Drive {
        return Err("--consent-drive needs --mode drive".into());
    }
    if a.approve_confirms && !a.drive_consent {
        return Err("--approve-confirms needs --consent-drive: confirmations are approved only under the user's explicit consent".into());
    }
    if a.text.as_ref().is_some_and(|text| text.trim().is_empty()) {
        return Err("--text needs a non-empty request".into());
    }
    Ok(a)
}

/// The command line of a client binary (Windows and Linux share it); printed
/// for a bad argument. Every flag is optional: `--help` says what each does.
pub const USAGE: &str = "usage: <client> [--fake] [--hold] [--brain URL] [--text TEXT] \
                        [--mode dry-run|background|guide|drive] [--private APP] [--seconds N] \
                        [--consent-drive --approve-confirms]";

/// `--help` or `-h` on the command line, as a flag: the value of `--text` or
/// another flag that takes one is a request, not a question for the client.
pub fn asked_for_help(args: &[String]) -> bool {
    let mut it = args.iter();
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "--help" | "-h" => return true,
            "--brain" | "--text" | "--mode" | "--private" | "--seconds" => {
                it.next();
            }
            _ => {}
        }
    }
    false
}

/// This binary's name for usage text: the file name it was started as, or
/// `fallback` when that cannot be read.
pub fn program_name(fallback: &str) -> String {
    std::env::args()
        .next()
        .and_then(|a| a.rsplit(['\\', '/']).next().map(str::to_string))
        .filter(|n| !n.is_empty())
        .unwrap_or_else(|| fallback.to_string())
}

/// What `--help` prints: the command line with this binary's name, then each
/// flag. A user who asks for help has made no mistake, so it is not an error.
pub fn help(program: &str) -> String {
    let mut lines = vec![format!(
        "usage: {program} [--fake] [--hold] [--brain URL] [--text TEXT] [--mode dry-run|background|guide|drive] \
         [--private APP] [--seconds N] [--consent-drive --approve-confirms]"
    )];
    lines.extend(
        [
            "",
            "Dry-run is the default: every step is planned and shown, nothing is posted.",
            "Esc twice stops the run.",
            "",
            "--fake          fake backends: nothing on this machine is captured or touched",
            "--hold          stay connected without a task, for a planner outside the brain: frames keep",
            "                flowing and command lines arrive through the brain's loopback control channel,",
            "                until stdin closes or --seconds run out",
            "--consent-drive the user's explicit consent to --mode drive for this run (real pointer",
            "                and key input, on the bound app only in Private mode); without it drive is refused",
            "--approve-confirms  answer the brain's confirmation requests with approval: the caller",
            "                decides who confirms; needs --consent-drive. Without it every confirmation is denied",
        ]
        .map(String::from),
    );
    lines.push(format!(
        "--brain URL     the brain's WebSocket address (default {DEFAULT_BRAIN_URL})"
    ));
    lines.extend(
        [
            "--text TEXT     what to do; without it the run only checks the connection",
            "--mode M        dry-run (default), background (acts inside the target app; the pointer never",
            "                moves) or guide (explains and points, never acts)",
            "--private APP   share and read only the running app APP (its executable name, e.g. notepad)",
            "--seconds N     stop after N seconds (default 30)",
        ]
        .map(String::from),
    );
    lines.join("\n")
}

/// The fake app instance `--private` binds to in fake runs.
pub const FAKE_TARGET: TargetBinding = TargetBinding {
    pid: 4242,
    start_time: 1,
};
const TASK_TIMEOUT: &str = "timed out before the task ended";
const HOLD_TIMEOUT: &str = "hold timed out before stdin closed";

/// Stay connected for a planner outside the brain (AI-Station addition, 2026-12-18).
///
/// The measured reason: the small vision model available on that machine repeats its
/// plan every turn instead of writing `done`, so a sent message would be sent again.
/// The station's own agent session plans instead: it reads the numbered accessibility
/// table and the frame through the brain's loopback control channel and sends each
/// command line through `act`. Nothing is planned here: the client keeps answering
/// the brain (a frame once a second, the element table after each) until stdin
/// closes or `budget` runs out. Esc twice still stops everything, and every command
/// still passes the mode gate and the user monitor in `Client`.
fn hold<T: Transport>(c: &mut Client<T>, budget: Duration) -> Result<(), String> {
    let start = Instant::now();
    let stdin_closed = Arc::new(AtomicBool::new(false));
    {
        // A reader thread: only the end of stdin matters, so lines typed on stdin are read and ignored.
        let flag = Arc::clone(&stdin_closed);
        std::thread::spawn(move || {
            use std::io::BufRead;
            let stdin = std::io::stdin();
            let mut line = String::new();
            let mut locked = stdin.lock();
            loop {
                line.clear();
                match locked.read_line(&mut line) {
                    Ok(0) | Err(_) => break,
                    Ok(_) => {}
                }
            }
            flag.store(true, Ordering::Relaxed);
        });
    }
    let mut last_frame = Duration::ZERO;
    loop {
        let remaining = budget.saturating_sub(start.elapsed());
        if remaining.is_zero() {
            return Err(HOLD_TIMEOUT.into());
        }
        c.poll_user()?;
        if c.stopped() {
            return Ok(());
        }
        c.pump(remaining.min(Duration::from_millis(100)))?;
        if c.stopped() {
            return Ok(());
        }
        if stdin_closed.load(Ordering::Relaxed) {
            return Ok(());
        }
        let now = start.elapsed();
        if now >= budget {
            return Err(HOLD_TIMEOUT.into());
        }
        if now.saturating_sub(last_frame) >= Duration::from_secs(1) {
            c.capture_once()?;
            last_frame = now;
        }
    }
}

/// The binaries' exit code for a run: 0 when the task finished (or there was
/// no task, only a connection check), 1 with the reason on stderr otherwise.
/// Lines already went to stdout, so a failed task still shows its results.
pub fn exit_code(result: Result<(), String>) -> i32 {
    match result {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("error: {e}");
            1
        }
    }
}

pub fn main(client_name: &str, real: fn() -> Result<Backends, String>) -> i32 {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let a = match parse_args(&args) {
        Ok(a) => a,
        Err(e) => {
            eprintln!("{e}");
            return 2;
        }
    };
    let backends = if a.fake {
        fakes::backends(a.private.as_ref().map(|_| FAKE_TARGET)).0
    } else {
        match real() {
            Ok(b) => b,
            Err(e) => {
                eprintln!("{e}");
                return 2;
            }
        }
    };
    exit_code(run_with_output(client_name, &a, backends, RunHooks::fake(), |line| {
        println!("{line}")
    }))
}

/// What an OS binary adds to [`run`]: the real Private-mode target and the
/// user-input monitor (low-level hooks on Windows).
pub struct RunHooks {
    /// The app instance `--private NAME` binds to.
    pub target: TargetBinding,
    /// User input from the OS monitor. The session owns it and polls it
    /// between brain messages and before every command (Esc twice stops
    /// everything, other input takes over).
    pub user_events: UserMonitor,
}

impl RunHooks {
    /// The hooks of a `--fake` run: the fake target and no user input.
    pub fn fake() -> Self {
        RunHooks {
            target: FAKE_TARGET,
            user_events: Box::new(Vec::new),
        }
    }
}

/// Connect, send one request, answer the brain until the task ends or time is up.
/// A timeout or a task the brain stopped is an error; its lines are dropped
/// (the binaries use [`run_with_output`], which prints them first).
pub fn run(client_name: &str, a: &Args, backends: Backends) -> Result<Vec<String>, String> {
    run_with(client_name, a, backends, RunHooks::fake())
}

/// [`run`] with a real target and a user-input monitor.
pub fn run_with(client_name: &str, a: &Args, backends: Backends, hooks: RunHooks) -> Result<Vec<String>, String> {
    let mut lines = Vec::new();
    run_with_output(client_name, a, backends, hooks, |line| lines.push(line))?;
    Ok(lines)
}

/// [`run_with`] that hands each line to `output` as it comes, so command
/// results and replies stay visible even when the task fails.
pub fn run_with_output(
    client_name: &str,
    a: &Args,
    backends: Backends,
    hooks: RunHooks,
    mut output: impl FnMut(String),
) -> Result<(), String> {
    // Don't submit a task the client would abandon at once.
    if a.text.is_some() && a.seconds == 0 {
        return Err(TASK_TIMEOUT.into());
    }
    let mut cfg = ClientConfig::new(client_name);
    cfg.mode = a.mode;
    cfg.drive_consent = a.drive_consent;
    if a.approve_confirms {
        cfg.confirm = ConfirmPolicy::Approve;
    }
    if let Some(name) = &a.private {
        // Select once. Capture still checks the bound instance on every frame.
        let display = if cfg.platform.as_deref() == Some("windows") {
            match backends.capture.displays().as_slice() {
                [] => return Err("no display".into()),
                [only] => only.id,
                displays => private_display(hooks.target, displays, &backends.capture.windows())
                    .ok_or_else(|| format!("no visible window of {name:?} on any display"))?,
            }
        } else {
            1
        };
        cfg.scope = CaptureScope::Private {
            display,
            binding: hooks.target,
            name: name.clone(),
        };
    }
    let t = WsTransport::connect(&a.brain, Duration::from_secs(5))?;
    let mut c = Client::new(cfg, t, backends);
    c.set_user_monitor(hooks.user_events);
    let created = c.start(Duration::from_secs(5))?;
    output(format!("session {} with {}", created.session, created.brain));
    c.capture_once()?;
    let outcome = match &a.text {
        None if a.hold => hold(&mut c, Duration::from_secs(a.seconds)),
        None => Ok(()), // a connection check
        Some(text) => {
            c.send_text(text)?;
            let start = Instant::now();
            wait_for_task(&mut c, Duration::from_secs(a.seconds), || start.elapsed())
        }
    };
    // Exit: let go of anything the agent still holds (the Drop does it too,
    // for error paths; this one reports what was released).
    let released = c.release_input();
    for r in &c.results {
        output(format!(
            "{} ok={} {}",
            r.cmd_id,
            r.ok,
            r.error.as_deref().unwrap_or_default()
        ));
    }
    for s in &c.said {
        output(format!("say: {s}"));
    }
    if c.stopped() {
        output("stopped: Esc pressed twice".into());
    }
    if !released.is_empty() {
        output(format!("released: {}", released.join(", ")));
    }
    outcome
}

/// Answer the brain until the task ends. `Ok` when it is done or the user
/// pressed Esc twice (their own stop, reported as a line); an error when the
/// brain stopped it or `budget` ran out. Polls take the remaining budget, so a
/// huge `--seconds` never overflows an `Instant`.
fn wait_for_task<T: Transport>(
    c: &mut Client<T>,
    budget: Duration,
    mut elapsed: impl FnMut() -> Duration,
) -> Result<(), String> {
    let mut last_frame = Duration::ZERO;
    loop {
        let remaining = budget.saturating_sub(elapsed());
        if remaining.is_zero() {
            break;
        }
        c.poll_user()?;
        if c.stopped() {
            return Ok(());
        }
        let event = c.pump(remaining.min(Duration::from_millis(100)))?;
        if c.stopped() {
            return Ok(()); // Esc twice while a batch ran
        }
        if let Some(BrainEvent::TaskUpdated(t)) = event {
            match t.state.as_str() {
                "done" => return Ok(()),
                "stopped" => return Err("task stopped".into()),
                _ => {}
            }
        }
        // A read can cross both the refresh interval and the task timeout.
        let now = elapsed();
        if now >= budget {
            break;
        }
        if now.saturating_sub(last_frame) >= Duration::from_secs(1) {
            c.capture_once()?;
            last_frame = elapsed();
        }
    }
    Err(TASK_TIMEOUT.into())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(v: &[&str]) -> Vec<String> {
        v.iter().map(|x| x.to_string()).collect()
    }

    #[test]
    fn refresh_only_while_the_task_is_pending() {
        use crate::protocol::{encode, ev};
        use crate::transport::mem_pair;
        use serde_json::json;

        let check = |states: &[&str], seconds, expected, frames| {
            let (transport, mut brain) = mem_pair();
            let (backends, h) = fakes::backends(Some(FAKE_TARGET));
            let mut cfg = ClientConfig::new("test");
            cfg.scope = CaptureScope::Private {
                display: 1,
                binding: FAKE_TARGET,
                name: "Fixture".into(),
            };
            let mut c = Client::new(cfg, transport, backends);
            let created = json!({"session": "s_1", "brain": "test"});
            brain
                .send_text(encode(ev::SESSION_CREATED, Some("s_1"), 0.0, 1, &created))
                .unwrap();
            c.start(Duration::from_secs(1)).unwrap();
            c.capture_once().unwrap();
            for (i, state) in states.iter().enumerate() {
                let task = json!({"task_id": 1, "state": state, "title": "test"});
                brain
                    .send_text(encode(ev::TASK_UPDATED, Some("s_1"), 1.0, i as u64 + 2, &task))
                    .unwrap();
            }
            // The first read reaches the one-second refresh boundary.
            let budget = Duration::from_secs(seconds);
            let mut clock = [0, 1, 1, 1].into_iter().map(Duration::from_secs);
            let outcome = wait_for_task(&mut c, budget, || clock.next().unwrap_or(budget));
            assert_eq!(outcome, expected);
            assert_eq!(*h.grabs.borrow(), frames);
            assert_eq!(h.ax_reads.borrow().len(), frames as usize);
        };
        check(&["done"], u64::MAX, Ok(()), 1);
        check(&["stopped"], 2, Err("task stopped".into()), 1);
        check(&["active"], 1, Err(TASK_TIMEOUT.into()), 1);
        check(&["active", "done"], 2, Ok(()), 2);
    }

    #[test]
    fn dry_run_is_the_default_and_drive_is_refused() {
        let a = parse_args(&s(&["--fake", "--text", "hi"])).unwrap();
        assert_eq!(
            (a.mode, a.fake, a.brain.as_str()),
            (Mode::DryRun, true, DEFAULT_BRAIN_URL)
        );
        assert!(parse_args(&s(&["--text", "  "])).is_err());
        assert!(
            parse_args(&s(&["--mode", "drive"])).is_err(),
            "drive needs explicit consent"
        );
        assert!(parse_args(&s(&["--mode"])).is_err());
        assert!(parse_args(&s(&["--bogus"])).is_err());
        // AI-Station: drive and approved confirmations are opt-in, one per flag.
        let drive = parse_args(&s(&["--mode", "drive", "--private", "notepad", "--consent-drive"])).unwrap();
        assert_eq!(
            (drive.mode, drive.drive_consent, drive.approve_confirms),
            (Mode::Drive, true, false)
        );
        let both = parse_args(&s(&["--mode", "drive", "--consent-drive", "--approve-confirms"])).unwrap();
        assert!(both.approve_confirms, "approved confirmations need the consent flag");
        assert!(
            parse_args(&s(&["--consent-drive"])).is_err(),
            "consent without drive mode"
        );
        assert!(
            parse_args(&s(&["--approve-confirms"])).is_err(),
            "approved confirmations need consent"
        );
        assert!(
            parse_args(&s(&[
                "--mode",
                "drive",
                "--consent-drive",
                "--approve-confirms",
                "--approve-confirms"
            ]))
            .is_ok()
        );
        let plain = parse_args(&s(&[])).unwrap();
        assert!(!plain.drive_consent && !plain.approve_confirms, "both default to off");
        assert!(!parse_args(&s(&[])).unwrap().hold, "--hold is opt-in");
        assert!(parse_args(&s(&["--hold", "--private", "notepad"])).unwrap().hold);
        assert!(
            help("freefall-windows").contains("--hold"),
            "--hold is described in --help"
        );
        let drive_help = help("freefall-windows");
        assert!(
            drive_help.contains("--consent-drive") && drive_help.contains("--approve-confirms"),
            "the drive flags are described in --help"
        );
        assert!(asked_for_help(&s(&["--help"])) && asked_for_help(&s(&["--text", "hi", "-h"])));
        assert!(
            !asked_for_help(&s(&["--text", "--help"])),
            "a request that happens to say --help"
        );
        let help = help("freefall-windows");
        assert!(help.starts_with("usage: freefall-windows [--fake] ["), "{help}");
        assert!(
            help.contains("--private APP") && help.contains(DEFAULT_BRAIN_URL),
            "{help}"
        );
        assert_eq!(
            parse_args(&s(&["--mode", "background", "--private", "FixtureApp"]))
                .unwrap()
                .private
                .as_deref(),
            Some("FixtureApp")
        );
    }
}
