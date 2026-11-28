//! The watch daemon: settle gate, exactly-once processing, polling fallback and SIGTERM.

mod common;

use std::io::Write;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use common::*;

fn spawn(s: &Sandbox) -> Child {
    Command::new(env!("CARGO_BIN_EXE_afrs"))
        .arg("-c")
        .arg(s.config_path())
        .arg("watch")
        .env_remove("AF_CONFIG")
        .env_remove("AF_INPUT")
        .env_remove("AF_OUTPUT")
        .env("AF_LOG", "afrs=trace")
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap()
}

/// Collect the daemon's log in the background so a full pipe can never block it.
fn spawn_logged(s: &Sandbox) -> (Child, std::sync::mpsc::Receiver<String>) {
    let mut child = spawn(s);
    let mut err = child.stderr.take().unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut buf = String::new();
        let _ = std::io::Read::read_to_string(&mut err, &mut buf);
        let _ = tx.send(buf);
    });
    (child, rx)
}

fn sigterm(child: &mut Child) -> Duration {
    let t = Instant::now();
    let st = Command::new("kill")
        .arg("-TERM")
        .arg(child.id().to_string())
        .status()
        .unwrap();
    assert!(st.success());
    loop {
        if let Some(status) = child.try_wait().unwrap() {
            assert!(status.success(), "exit status {status:?}");
            return t.elapsed();
        }
        assert!(
            t.elapsed() < Duration::from_secs(5),
            "did not stop after SIGTERM"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn wait_for(cond: impl Fn() -> bool, timeout: Duration) -> bool {
    let t = Instant::now();
    while t.elapsed() < timeout {
        if cond() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    cond()
}

/// Stop the daemon and return its log, for failure messages.
fn log_of(mut child: Child, log: std::sync::mpsc::Receiver<String>) -> String {
    let _ = child.kill();
    let _ = child.wait();
    log.recv_timeout(Duration::from_secs(2)).unwrap_or_default()
}

fn journal_lines(s: &Sandbox) -> usize {
    std::fs::read_to_string(s.journal())
        .map(|t| t.lines().count())
        .unwrap_or(0)
}

#[test]
fn processes_after_writes_settle_exactly_once() {
    let s = Sandbox::new();
    s.write_config(
        "action = \"hardlink\"\nscan_interval_secs = 0",
        "[[watch]]\ninput = \"$IN\"\noutput = \"$OUT\"\nkind = \"auto\"\n",
    );
    // settle_secs is 0 from the sandbox; use 2 here.
    let cfg = std::fs::read_to_string(s.config_path())
        .unwrap()
        .replace("settle_secs = 0", "settle_secs = 2");
    std::fs::write(s.config_path(), cfg).unwrap();

    let (mut child, log) = spawn_logged(&s);
    std::thread::sleep(Duration::from_millis(500));

    // A download arriving in chunks, each gap shorter than the settle time.
    let dir = s.input().join("The.Matrix.1999.1080p.BluRay.x264-GRP");
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("The.Matrix.1999.1080p.BluRay.x264-GRP.mkv");
    let mut f = std::fs::File::create(&file).unwrap();
    let start = Instant::now();
    for _ in 0..4 {
        f.write_all(&[7u8; 4096]).unwrap();
        f.flush().unwrap();
        std::thread::sleep(Duration::from_millis(600));
        assert!(
            s.library().is_empty(),
            "processed while still being written"
        );
    }
    drop(f);
    let done = wait_for(|| !s.library().is_empty(), Duration::from_secs(8));
    if !done {
        panic!("never processed\n{}", log_of(child, log));
    }
    assert!(
        start.elapsed() >= Duration::from_millis(2400 + 2000),
        "settle gate not respected"
    );
    assert_eq!(s.library(), ["The Matrix (1999)/The Matrix (1999).mkv"]);
    assert_eq!(
        std::fs::metadata(s.output().join("The Matrix (1999)/The Matrix (1999).mkv"))
            .unwrap()
            .len(),
        4 * 4096
    );

    // A later, unrelated download does not reprocess the first one.
    s.file("The.Thing.1982.1080p.mkv", b"thing");
    assert!(
        wait_for(|| s.library().len() == 2, Duration::from_secs(8)),
        "{:?}",
        s.library()
    );
    std::thread::sleep(Duration::from_millis(2500));
    assert_eq!(journal_lines(&s), 2, "each file is processed exactly once");

    let took = sigterm(&mut child);
    assert!(took < Duration::from_secs(2), "SIGTERM took {took:?}");
}

#[test]
fn incomplete_downloads_wait_for_completion() {
    let s = Sandbox::new();
    s.write_config(
        "action = \"copy\"\nscan_interval_secs = 0",
        "[[watch]]\ninput = \"$IN\"\noutput = \"$OUT\"\nkind = \"auto\"\n",
    );
    let (mut child, log) = spawn_logged(&s);
    std::thread::sleep(Duration::from_millis(500));
    let dir = s.input().join("Show.Name.S01.1080p.WEB");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("Show.Name.S01E01.1080p.WEB.mkv"), b"e1").unwrap();
    std::fs::write(dir.join("Show.Name.S01E02.1080p.WEB.mkv.part"), b"e2").unwrap();
    std::thread::sleep(Duration::from_millis(1500));
    assert!(
        s.library().is_empty(),
        "a unit with .part files must wait: {:?}",
        s.library()
    );
    std::fs::rename(
        dir.join("Show.Name.S01E02.1080p.WEB.mkv.part"),
        dir.join("Show.Name.S01E02.1080p.WEB.mkv"),
    )
    .unwrap();
    if !wait_for(|| s.library().len() == 2, Duration::from_secs(5)) {
        panic!("{:?}\n{}", s.library(), log_of(child, log));
    }
    sigterm(&mut child);
}

#[test]
fn polling_fallback_without_inotify() {
    let s = Sandbox::new();
    s.write_config(
        "action = \"copy\"\ninotify = false\nscan_interval_secs = 1",
        "[[watch]]\ninput = \"$IN\"\noutput = \"$OUT\"\nkind = \"auto\"\n",
    );
    let (mut child, _log) = spawn_logged(&s);
    std::thread::sleep(Duration::from_millis(300));
    s.file("The.Matrix.1999.1080p.BluRay.x264-GRP.mkv", b"neo");
    assert!(
        wait_for(|| s.library().len() == 1, Duration::from_secs(5)),
        "{:?}",
        s.library()
    );
    let took = sigterm(&mut child);
    assert!(took < Duration::from_secs(2), "SIGTERM took {took:?}");
}

#[test]
fn existing_files_are_processed_on_startup() {
    let s = Sandbox::new();
    s.write_config(
        "action = \"copy\"\nscan_interval_secs = 0",
        "[[watch]]\ninput = \"$IN\"\noutput = \"$OUT\"\nkind = \"auto\"\n",
    );
    s.file("The.Thing.1982.1080p.mkv", b"thing");
    let (mut child, _log) = spawn_logged(&s);
    assert!(wait_for(|| s.library().len() == 1, Duration::from_secs(5)));
    sigterm(&mut child);
}

#[test]
fn refuses_to_run_with_no_way_to_notice_files() {
    let s = Sandbox::new();
    s.write_config(
        "inotify = false\nscan_interval_secs = 0",
        "[[watch]]\ninput = \"$IN\"\noutput = \"$OUT\"\n",
    );
    let o = s.afrs(&["watch"]);
    assert!(!o.status.success());
    assert!(stderr(&o).contains("nothing would ever be processed"));
}
