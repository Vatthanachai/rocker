//! What containers have to do. Every scenario runs both without root, in a user
//! namespace, and with root.

use std::fs;
use std::thread;
use std::time::{Duration, Instant};

use rustix::process::Signal;
use rustix::termios::LocalModes;
use serde_json::json;

use super::container::{Rocker, eventually};
use super::layer::{Layer, header};
use super::list;
use super::terminal::Session;

/// Turns every scenario into a test with the given attribute.
macro_rules! test_scenarios {
    ($mode:expr, $attribute:tt) => {
        $crate::common::scenarios::test_scenarios! { $mode, $attribute:
            the_command_is_pid_1_and_sees_only_the_container,
            files_stay_in_the_container_that_wrote_them,
            the_host_name_is_separate,
            exit_codes_follow_docker,
            a_signal_becomes_an_exit_code,
            options_override_the_image,
            a_missing_image_is_pulled,
            output_and_input_are_passed_through,
            a_closed_output_ends_the_writer,
            containers_are_recorded_unless_removed,
            the_third_request_to_stop_is_final,
            a_signal_reaches_the_command,
            a_hangup_ends_the_container,
            the_container_dies_with_its_supervisor,
            a_shell_can_be_used_in_a_terminal,
            the_terminal_is_restored_after_a_kill,
            a_terminal_needs_a_terminal,
            closing_the_terminal_ends_the_container,
            a_hangup_is_noticed_without_a_signal,
            containers_are_listed_and_removed,
            shared_layers_survive_the_removal_of_an_image,
            abandoned_containers_are_recovered,
            a_killed_command_is_noticed,
            a_damaged_container_can_be_removed,
            root_in_the_container_is_restricted,
            the_container_has_the_usual_mounts,
            symlinks_of_the_image_stay_inside,
            the_working_directory_is_inside,
            containers_can_be_started_at_the_same_time,
            a_layer_may_occur_twice,
            the_root_directory_keeps_its_mode,
        }
    };
    ($mode:expr, $attribute:tt: $($name:ident,)*) => {$(
        #[test]
        # $attribute
        fn $name() {
            $crate::common::scenarios::$name(&$crate::common::container::Rocker::new($mode));
        }
    )*};
}
pub(crate) use test_scenarios;

/// Says `ready` and then ignores requests to stop. `sleep` runs in the
/// background, because a shell handles signals only between commands.
const STUBBORN: &str = "trap 'echo got INT' INT; trap 'echo got TERM' TERM; trap 'echo got HUP' HUP
    echo ready; while :; do sleep 60 & wait; done";

/// AC-002-3
pub fn the_command_is_pid_1_and_sees_only_the_container(rocker: &Rocker) {
    let image = rocker.tools();
    let script = "echo $$; cd /proc; for p in [0-9]*; do read name < $p/comm; echo $p $name; done";
    let output = rocker
        .rocker(&["run", "--rm", &image, "sh", "-c", script])
        .ok();
    assert_eq!(output, "1\n1 sh\n");
}

/// AC-002-4
pub fn files_stay_in_the_container_that_wrote_them(rocker: &Rocker) {
    let image = rocker.tools();
    rocker
        .rocker(&[
            "run",
            "--name",
            "writer",
            &image,
            "sh",
            "-c",
            "echo x > /probe; cat /probe",
        ])
        .ok();
    assert!(!std::path::Path::new("/probe").exists());
    let id = &rocker.containers()[0];
    let container = rocker.root().join("containers").join(id);
    assert!(container.join("upper/probe").exists());
    for layer in list(&rocker.root().join("layers")) {
        assert!(
            !rocker
                .root()
                .join("layers")
                .join(layer)
                .join("diff/probe")
                .exists()
        );
    }
    let second = rocker.rocker(&["run", "--rm", &image, "cat", "/probe"]);
    assert_eq!(second.code, Some(1), "{second:?}");
    // The host does not see the mounted file system.
    assert!(list(&container.join("rootfs")).is_empty());
}

/// AC-002-5
pub fn the_host_name_is_separate(rocker: &Rocker) {
    let image = rocker.tools();
    let host = || rustix::system::uname().nodename().to_owned();
    let before = host();
    let script = "hostname; hostname changed 2>/dev/null; echo $HOSTNAME";
    let output = rocker.rocker(&["run", &image, "sh", "-c", script]).ok();
    assert_eq!(host(), before);
    let id = &rocker.containers()[0][..12];
    assert_eq!(output, format!("{id}\n{id}\n"));
}

/// AC-002-6 and AC-002-7
pub fn exit_codes_follow_docker(rocker: &Rocker) {
    let image = rocker.tools();
    for (args, expected) in [
        (&["sh", "-c", "exit 0"][..], 0),
        (&["sh", "-c", "exit 3"], 3),
        (&["sh", "-c", "exit 255"], 255),
        (&["/etc"], 126),
        // Exists, but is neither executable nor a program.
        (&["/etc/passwd"], 126),
        (&["does-not-exist"], 127),
        (&["/does/not/exist"], 127),
        (&[""], 127),
        // The rest of the line belongs to the command.
        (&["sh", "-c", "exit $#", "sh", "--rm", "-x"], 2),
    ] {
        let ran = rocker.rocker(&[&["run", "--rm", &image], args].concat());
        assert_eq!(ran.code, Some(expected), "{args:?}: {ran:?}");
        if expected == 126 || expected == 127 {
            assert!(ran.stderr.starts_with("rocker: "), "{ran:?}");
            assert!(ran.stderr.contains(args[0]), "{ran:?}");
        }
    }
    for args in [
        &["run", "--nope", &image, "true"][..],
        &["run", "--rm", "--user", "nobody-here", &image, "sh"],
        &["run", "--rm", "--name", "not valid", &image, "sh"],
        &["run", "--rm", "--env", "=x", &image, "sh"],
        &["run", "--rm", "--entrypoint", "", &image],
    ] {
        let ran = rocker.rocker(args);
        assert_eq!(ran.code, Some(125), "{ran:?}");
        assert!(!ran.stderr.is_empty());
    }
    assert!(rocker.containers().is_empty());
}

/// AC-002-6, for signals.
pub fn a_signal_becomes_an_exit_code(rocker: &Rocker) {
    let image = rocker.tools();
    // PID 1 cannot kill itself, but its children can be killed.
    let ran = rocker.rocker(&[
        "run",
        "--rm",
        &image,
        "sh",
        "-c",
        "sh -c 'kill -9 $$'; exit $?",
    ]);
    assert_eq!(ran.code, Some(137), "{ran:?}");
}

/// AC-002-8 and AC-002-9
pub fn options_override_the_image(rocker: &Rocker) {
    rocker.tools();
    let config = json!({
        "Entrypoint": ["sh", "-c", "echo \"$A $B $PWD $*\"", "sh"],
        "Cmd": ["default"],
        "Env": ["PATH=/bin", "A=image", "B=image"],
        "WorkingDir": "/made/for/image",
    });
    let layers = [super::container::tools_layer()];
    let image = rocker.image("configured", config, &layers);
    let run = |args: &[&str]| rocker.rocker(&[&["run", "--rm"], args].concat()).ok();
    assert_eq!(run(&[&image]), "image image /made/for/image default\n");
    assert_eq!(
        run(&["-e", "A=x=y", "-w", "/other", &image, "one", "two"]),
        "x=y image /other one two\n"
    );
    assert_eq!(
        run(&["--entrypoint", "env", &image]).lines().next(),
        Some("PATH=/bin")
    );
    // Values without `=` come from the host.
    let mut command = rocker.command(&["run", "--rm", "-e", "B", &image]);
    let output = command.env("B", "host").output().unwrap();
    assert_eq!(output.stdout, b"image host /made/for/image default\n");
}

/// AC-002-2
pub fn a_missing_image_is_pulled(rocker: &Rocker) {
    let config = json!({"Cmd": ["sh", "-c", "echo hello"], "Env": ["PATH=/bin"]});
    let layers = [super::container::tools_layer()];
    rocker
        .registry
        .publish_config("remote", "1", &layers, config);
    let image = rocker.registry.reference("remote:1").to_string();
    let ran = rocker.rocker(&["run", "--rm", &image]);
    assert_eq!(
        (ran.code, ran.stdout.as_str()),
        (Some(0), "hello\n"),
        "{ran:?}"
    );
    assert!(ran.stderr.contains("Pull"), "{ran:?}");

    // The second time nothing is downloaded.
    rocker.registry.clear_requests();
    let ran = rocker.rocker(&["run", "--rm", &image]);
    assert_eq!((ran.stdout.as_str(), ran.stderr.as_str()), ("hello\n", ""));
    assert!(rocker.registry.requests().is_empty());

    let missing = rocker.registry.reference("nope:1").to_string();
    let ran = rocker.rocker(&["run", "--rm", &missing]);
    assert_eq!(ran.code, Some(125));
    assert!(ran.stderr.contains(&missing), "{ran:?}");
}

pub fn output_and_input_are_passed_through(rocker: &Rocker) {
    let image = rocker.tools();
    let ran = rocker.rocker(&["run", "--rm", &image, "sh", "-c", "echo out; echo err >&2"]);
    assert_eq!(
        (ran.stdout.as_str(), ran.stderr.as_str()),
        ("out\n", "err\n")
    );

    // More than fits into any buffer, right before the end.
    let script = "dd if=/dev/zero bs=1024 count=3000 2>/dev/null";
    let output = rocker
        .rocker(&["run", "--rm", &image, "sh", "-c", script])
        .ok();
    assert_eq!(output.len(), 3000 * 1024);

    let input = "line\n".repeat(100_000);
    let ran = rocker.with_input(&["run", "--rm", "-i", &image, "cat"], input.as_bytes());
    assert_eq!(ran.ok(), input);
    // Without -i nothing is read.
    let ran = rocker.with_input(&["run", "--rm", &image, "cat"], b"secret");
    assert_eq!(ran.ok(), "");

    // Programs open these files instead of using what they inherited.
    let script = "echo a > /dev/stdout; echo b > /dev/stderr; [ -t 1 ] && echo terminal; exit 0";
    let ran = rocker.rocker(&["run", "--rm", &image, "sh", "-c", script]);
    assert_eq!((ran.stdout.as_str(), ran.stderr.as_str()), ("a\n", "b\n"));
}

/// The reader goes away first, as in `rocker run ... | head`.
pub fn a_closed_output_ends_the_writer(rocker: &Rocker) {
    let image = rocker.tools();
    // SIGPIPE does not end a PID 1, but writing fails.
    let script = "while echo y; do :; done";
    let mut started = rocker.start(&["run", "--rm", &image, "sh", "-c", script]);
    assert_eq!(started.line(), "y");
    started.close_output();
    started.wait(Duration::from_secs(5));
    assert!(rocker.containers().is_empty());
}

/// The part of AC-002-11 and AC-005-1 that needs no `ps`.
pub fn containers_are_recorded_unless_removed(rocker: &Rocker) {
    let image = rocker.tools();
    let mounts = || fs::read_to_string("/proc/self/mountinfo").unwrap();
    let before = mounts();
    for script in ["exit 0", "exit 7"] {
        rocker.rocker(&["run", "--rm", &image, "sh", "-c", script]);
        rocker.rocker(&["run", "--rm", &image, "/etc"]);
        assert!(rocker.containers().is_empty());
    }
    let ran = rocker.rocker(&["run", "--name", "kept", &image, "sh", "-c", "exit 7"]);
    assert_eq!(ran.code, Some(7));
    let id = rocker.containers()[0].clone();
    let state = rocker.state(&id);
    assert_eq!(state["status"], "exited");
    assert_eq!(state["exit_code"], 7);
    assert!(state["started_at"].is_string() && state["finished_at"].is_string());

    let ran = rocker.rocker(&["run", "--name", "kept", &image, "sh"]);
    assert_eq!(ran.code, Some(125));
    assert!(ran.stderr.contains("kept"), "{ran:?}");
    assert_eq!(rocker.containers().len(), 1);

    // One that could not start is kept as well.
    rocker.rocker(&["run", "--name", "failed", &image, "/etc"]);
    let ids = rocker.containers();
    let failed = ids.iter().find(|other| **other != id).unwrap();
    assert_eq!(rocker.state(failed)["status"], "created");
    assert!(list(&rocker.root().join("tmp")).is_empty());
    assert_eq!(mounts(), before);
}

/// AC-002-12
pub fn the_third_request_to_stop_is_final(rocker: &Rocker) {
    let image = rocker.tools();
    let mut started = rocker.start(&["run", &image, "sh", "-c", STUBBORN]);
    assert_eq!(started.line(), "ready");
    started.signal(Signal::INT);
    assert_eq!(started.line(), "got INT");
    started.signal(Signal::TERM);
    assert_eq!(started.line(), "got TERM");
    thread::sleep(Duration::from_millis(300));
    assert!(started.is_running());
    started.signal(Signal::INT);
    assert_eq!(started.wait(Duration::from_secs(2)), Some(137));
    let state = rocker.state(&rocker.containers()[0]);
    assert_eq!(
        (&state["status"], &state["exit_code"]),
        (&json!("exited"), &json!(137))
    );
}

pub fn a_signal_reaches_the_command(rocker: &Rocker) {
    let image = rocker.tools();
    let script = "trap 'exit 9' USR1; echo ready; while :; do sleep 60 & wait; done";
    let mut started = rocker.start(&["run", "--rm", &image, "sh", "-c", script]);
    assert_eq!(started.line(), "ready");
    started.signal(Signal::USR1);
    assert_eq!(started.wait(Duration::from_secs(5)), Some(9));
    assert!(rocker.containers().is_empty());
}

/// AC-002-13, for a program that ignores the hangup.
pub fn a_hangup_ends_the_container(rocker: &Rocker) {
    let image = rocker.tools();
    let mut started = rocker.start(&["run", &image, "sh", "-c", STUBBORN]);
    assert_eq!(started.line(), "ready");
    let start = Instant::now();
    started.signal(Signal::HUP);
    assert_eq!(started.line(), "got HUP");
    assert_eq!(started.wait(Duration::from_secs(12)), Some(137));
    assert!(start.elapsed() > Duration::from_secs(9));
    assert_eq!(rocker.state(&rocker.containers()[0])["status"], "exited");
}

/// Nothing may go on running without a supervisor.
pub fn the_container_dies_with_its_supervisor(rocker: &Rocker) {
    let image = rocker.tools();
    let marker = format!("6{:07}", std::process::id());
    let script = format!("trap '' HUP INT TERM; echo ready; sleep {marker}");
    let mut started = rocker.start(&["run", &image, "sh", "-c", &script]);
    assert_eq!(started.line(), "ready");
    eventually("the command runs", || is_running(&marker));
    started.signal(Signal::KILL);
    eventually("the command is gone", || !is_running(&marker));
}

pub fn is_running(argument: &str) -> bool {
    pid_of(argument).is_some()
}

/// Process of the host whose program is `sleep` with this argument.
fn pid_of(argument: &str) -> Option<i32> {
    let wanted = format!("sleep\0{argument}\0");
    fs::read_dir("/proc").unwrap().find_map(|entry| {
        let entry = entry.unwrap();
        let command = fs::read(entry.path().join("cmdline")).unwrap_or_default();
        let pid = entry.file_name().to_str()?.parse().ok()?;
        (command == wanted.as_bytes()).then_some(pid)
    })
}

/// AC-002-10
pub fn a_shell_can_be_used_in_a_terminal(rocker: &Rocker) {
    let image = rocker.tools();
    let mut session = Session::start(rocker, &["run", "--rm", "-it", &image, "sh"]);
    session.type_text("echo sum-$((20+3))\n");
    session.expect("sum-23");
    let during = session.attributes();
    assert!(
        !during
            .local_modes
            .contains(LocalModes::ICANON | LocalModes::ISIG)
    );
    session.type_text("[ -t 0 ] && [ -t 1 ] && [ -t 2 ] && echo $TERM-$$; stty size\n");
    session.expect("xterm-1\r\n");
    session.expect("30 100\r\n");
    session.resize(40, 120);
    // The size arrives with a signal, a moment later.
    session.type_text("while [ \"$(stty size)\" != '40 120' ]; do sleep 0.05; done; echo big-$?\n");
    session.expect("big-0");
    // Ctrl-C belongs to the program in the container.
    session.type_text("echo wait-$((1+1)); sleep 60\n");
    session.expect("wait-2");
    thread::sleep(Duration::from_millis(200));
    session.type_text("\x03");
    session.type_text("echo after-$((2+2)); echo on-console-$((3+3)) > /dev/console\n");
    session.expect("after-4");
    session.expect("on-console-6");
    session.type_text("exit 5\n");
    assert_eq!(session.wait(Duration::from_secs(5)), Some(5));
    let (before, after) = (&session.original, session.attributes());
    assert_eq!(after.local_modes, before.local_modes);
    assert_eq!(after.input_modes, before.input_modes);
    assert_eq!(after.output_modes, before.output_modes);
    assert_eq!(after.control_modes, before.control_modes);
    assert!(rocker.containers().is_empty());
}

/// The terminal has to work again after a container that ended badly.
pub fn the_terminal_is_restored_after_a_kill(rocker: &Rocker) {
    let image = rocker.tools();
    let mut session = Session::start(
        rocker,
        &["run", "--rm", "-it", &image, "sh", "-c", STUBBORN],
    );
    session.expect("ready");
    let pid = rustix::process::Pid::from_child(&session.child);
    for _ in 0..3 {
        rustix::process::kill_process(pid, Signal::TERM).unwrap();
        // Signals of the same kind are merged until they are received.
        thread::sleep(Duration::from_millis(100));
    }
    assert_eq!(session.wait(Duration::from_secs(2)), Some(137));
    assert_eq!(
        session.attributes().local_modes,
        session.original.local_modes
    );

    // A command that does not start must not leave it changed either.
    let mut session = Session::start(rocker, &["run", "--rm", "-it", &image, "nope"]);
    assert_eq!(session.wait(Duration::from_secs(5)), Some(127));
    assert_eq!(
        session.attributes().local_modes,
        session.original.local_modes
    );
}

pub fn a_terminal_needs_a_terminal(rocker: &Rocker) {
    let image = rocker.tools();
    let ran = rocker.rocker(&["run", "-it", &image, "sh"]);
    assert_eq!(ran.code, Some(125), "{ran:?}");
    assert!(ran.stderr.contains("terminal"), "{ran:?}");
    assert!(rocker.containers().is_empty());
    // Output alone may go anywhere.
    let script = "[ -t 1 ] && [ -t 0 ] && echo yes >&2";
    let ran = rocker.rocker(&["run", "--rm", "-t", &image, "sh", "-c", script]);
    assert_eq!(ran.ok(), "yes\r\n");
}

/// AC-002-13
pub fn closing_the_terminal_ends_the_container(rocker: &Rocker) {
    let image = rocker.tools();
    // At the same time, because both have to wait for the time limit.
    let mut sessions = [&["-it"][..], &[]].map(|options| {
        let args = [&["run"], options, &[&image, "sh", "-c", STUBBORN]].concat();
        let session = Session::start(rocker, &args);
        session.expect("ready");
        session
    });
    for session in &mut sessions {
        session.close();
    }
    let start = Instant::now();
    for session in &mut sessions {
        let left = Duration::from_secs(12).saturating_sub(start.elapsed());
        session.wait(left);
    }
    assert!(
        start.elapsed() > Duration::from_secs(9),
        "SIGHUP was not ignored"
    );
    let ids = rocker.containers();
    assert_eq!(ids.len(), 2);
    for id in ids {
        assert_eq!(rocker.state(&id)["status"], "exited");
    }
}

/// `sudo` can stand between the terminal and rocker without passing on the
/// signal, which then only shows as a terminal that is gone.
pub fn a_hangup_is_noticed_without_a_signal(rocker: &Rocker) {
    let image = rocker.tools();
    let script = "trap 'exit 6' HUP; echo ready; while :; do sleep 60 & wait; done";
    let args = ["run", "--rm", &image, "sh", "-c", script];
    let mut session = Session::start_without_signals(rocker, &args);
    session.expect("ready");
    session.close();
    eventually("the container ends", || rocker.containers().is_empty());
}

/// AC-003-2, AC-003-3, AC-003-7 and AC-004-4
pub fn containers_are_listed_and_removed(rocker: &Rocker) {
    for args in [&["ps"][..], &["ps", "-a"]] {
        assert_eq!(rocker.rocker(args).ok().lines().count(), 1);
    }
    let image = rocker.tools();
    rocker.rocker(&["run", "--name", "done", &image, "sh", "-c", "exit 3"]);
    let id = rocker.containers()[0].clone();
    let script = "echo ready; sleep 60; exit 0";
    let mut started = rocker.start(&["run", "--name", "busy", &image, "sh", "-c", script]);
    started.line();

    let running = rocker.rocker(&["ps"]).ok();
    assert_eq!(running.lines().count(), 2, "{running}");
    assert!(
        running.contains("busy") && running.contains(" Up "),
        "{running}"
    );
    let all = rocker.rocker(&["ps", "-a"]).ok();
    assert_eq!(all.lines().count(), 3, "{all}");
    let row = all.lines().find(|line| line.ends_with("done")).unwrap();
    assert!(row.starts_with(&id[..12]), "{row}");
    assert!(
        row.contains(&image) && row.contains("\"sh -c exit 3\""),
        "{row}"
    );
    assert!(row.contains("Exited (3) "), "{row}");

    // Running containers are protected.
    let ran = rocker.rocker(&["rm", "busy"]);
    assert_eq!(ran.code, Some(1));
    assert!(ran.stderr.contains("busy"), "{ran:?}");
    assert!(started.is_running());
    let ran = rocker.rocker(&["rmi", &image]);
    assert_eq!(ran.code, Some(1));
    assert!(
        ran.stderr.contains("busy") && ran.stderr.contains("done"),
        "{ran:?}"
    );

    let ran = rocker.rocker(&["rm", "missing", &id[..6]]);
    assert_eq!(ran.code, Some(1));
    assert_eq!(ran.stderr, "rocker: no such container: missing\n");
    assert_eq!(ran.stdout, format!("{}\n", &id[..6]));
    let all = rocker.rocker(&["ps", "-a"]).ok();
    assert!(!all.contains("done") && all.contains("busy"), "{all}");
    assert!(list(&rocker.root().join("tmp")).is_empty());
}

/// AC-003-6
pub fn shared_layers_survive_the_removal_of_an_image(rocker: &Rocker) {
    let config = json!({"Env": ["PATH=/bin"]});
    let own = |name: &str| Layer::new().file("own", name).finish();
    let tools = super::container::tools_layer();
    let first = rocker.image("first", config.clone(), &[tools.clone(), own("first")]);
    let second = rocker.image("second", config, &[tools, own("second")]);
    rocker.rocker(&["rmi", &first]).ok();
    assert_eq!(list(&rocker.root().join("layers")).len(), 2);
    let output = rocker.rocker(&["run", "--rm", &second, "cat", "/own"]).ok();
    assert_eq!(output, "second");
}

/// AC-005-2 when the supervisor is killed, and what the next command finds
/// after a restart, AC-005-3.
pub fn abandoned_containers_are_recovered(rocker: &Rocker) {
    let image = rocker.tools();
    for args in [&["--name", "kept"][..], &["--name", "temporary", "--rm"]] {
        let command = [
            &["run"],
            args,
            &[&image, "sh", "-c", "echo ready; sleep 60"],
        ]
        .concat();
        let mut started = rocker.start(&command);
        started.line();
        started.signal(Signal::KILL);
        started.wait(Duration::from_secs(5));
    }
    assert_eq!(rocker.containers().len(), 2);
    assert_eq!(rocker.rocker(&["ps"]).ok().lines().count(), 1);
    let all = rocker.rocker(&["ps", "-a"]).ok();
    assert!(
        all.contains("kept") && all.contains("Exited (255)"),
        "{all}"
    );
    assert!(!all.contains("temporary"), "{all}");
    rocker.rocker(&["rm", "kept"]).ok();
    assert!(rocker.containers().is_empty());
}

/// AC-005-2 when the main process is killed.
pub fn a_killed_command_is_noticed(rocker: &Rocker) {
    let image = rocker.tools();
    let marker = format!("7{:07}", std::process::id());
    let mut started = rocker.start(&["run", "--name", "victim", &image, "sleep", &marker]);
    eventually("the command runs", || pid_of(&marker).is_some());
    let pid = rustix::process::Pid::from_raw(pid_of(&marker).unwrap()).unwrap();
    rustix::process::kill_process(pid, Signal::KILL).unwrap();
    assert_eq!(started.wait(Duration::from_secs(5)), Some(137));
    let all = rocker.rocker(&["ps", "-a"]).ok();
    assert!(all.contains("Exited (137)"), "{all}");
    rocker.rocker(&["rm", "victim"]).ok();
}

pub fn a_damaged_container_can_be_removed(rocker: &Rocker) {
    let image = rocker.tools();
    rocker
        .rocker(&["run", "--name", "good", &image, "sh", "-c", ":"])
        .ok();
    rocker
        .rocker(&["run", "--name", "bad", &image, "sh", "-c", ":"])
        .ok();
    let all = rocker.rocker(&["ps", "-a"]).ok();
    let row = all.lines().find(|line| line.ends_with("bad")).unwrap();
    let short = row.split(' ').next().unwrap();
    let id = rocker
        .containers()
        .into_iter()
        .find(|id| id.starts_with(short))
        .unwrap();
    let state = rocker
        .root()
        .join("containers")
        .join(&id)
        .join("state.json");
    fs::write(state, "{").unwrap();

    let ran = rocker.rocker(&["ps", "-a"]);
    assert!(ran.stderr.contains(&id), "{ran:?}");
    let output = ran.ok();
    assert!(
        output.contains("good") && !output.contains("bad"),
        "{output}"
    );
    rocker.rocker(&["rm", short]).ok();
    assert_eq!(rocker.containers().len(), 1);
}

/// AC-018-1, AC-018-2 and AC-018-6
pub fn root_in_the_container_is_restricted(rocker: &Rocker) {
    let image = rocker.tools();
    let sh = |script: &str| rocker.rocker(&["run", "--rm", &image, "sh", "-c", script]);

    let ran = sh("mount -t tmpfs none /mnt");
    assert_ne!(ran.code, Some(0), "{ran:?}");
    let ran = sh("mount -t tmpfs none /etc");
    assert_ne!(ran.code, Some(0), "{ran:?}");

    // The current time, so that nothing would change if this worked.
    let ran = sh("date -s \"$(date '+%Y-%m-%d %H:%M:%S.%N')\"");
    assert_ne!(ran.code, Some(0), "{ran:?}");
    assert!(ran.stderr.contains("not permitted"), "{ran:?}");
    // Writing the current value changes nothing, even if it worked.
    let ran = sh("read v < /proc/sys/kernel/panic; echo $v > /proc/sys/kernel/panic");
    assert_ne!(ran.code, Some(0), "{ran:?}");
    // Opened but never written.
    for path in ["/proc/sysrq-trigger", "/sys/kernel/uevent_helper"] {
        let ran = sh(&format!(": >> {path}"));
        assert_ne!(ran.code, Some(0), "{path}: {ran:?}");
    }
    // Hidden files are empty.
    let output = sh("cat /proc/keys /proc/timer_list; ls -A /sys/firmware /proc/acpi 2>/dev/null");
    let left: Vec<&str> = output
        .stdout
        .lines()
        .filter(|line| !line.is_empty() && !line.ends_with(':'))
        .collect();
    assert!(left.is_empty(), "{output:?}");

    let docker: u64 = [0, 1, 3, 4, 5, 6, 7, 8, 10, 13, 18, 27, 29, 31]
        .iter()
        .map(|bit| 1_u64 << bit)
        .sum();
    let status = sh("cat /proc/self/status").ok();
    for name in ["CapInh", "CapPrm", "CapEff", "CapBnd", "CapAmb"] {
        let line = status.lines().find(|line| line.starts_with(name)).unwrap();
        let value = u64::from_str_radix(line.split_whitespace().nth(1).unwrap(), 16).unwrap();
        assert_eq!(value & !docker, 0, "{line}");
        if name == "CapInh" || name == "CapAmb" {
            assert_eq!(value, 0, "{line}");
        } else {
            // Without MKNOD.
            assert_eq!(value, docker & !(1 << 27), "{line}");
        }
    }
}

/// Everything rocker mounts is there, and nothing of the host.
pub fn the_container_has_the_usual_mounts(rocker: &Rocker) {
    let image = rocker.tools();
    let script = "cat /proc/self/mountinfo; ls -l /proc/self/fd | cat; ls /dev; \
                  echo x > /dev/null; echo x > /dev/shm/x; cat /proc/self/cgroup";
    let output = rocker
        .rocker(&["run", "--rm", &image, "sh", "-c", script])
        .ok();
    for (path, kind) in [
        ("/", "overlay"),
        ("/proc", "proc"),
        ("/dev", "tmpfs"),
        ("/dev/pts", "devpts"),
        ("/dev/shm", "tmpfs"),
        ("/dev/mqueue", "mqueue"),
        ("/sys", "sysfs"),
        ("/sys/fs/cgroup", "cgroup2"),
    ] {
        let found = output.lines().any(|line| {
            line.split(' ').nth(4) == Some(path) && line.contains(&format!(" - {kind} "))
        });
        assert!(found, "{path} in {output}");
    }
    for name in [
        "null", "zero", "full", "random", "urandom", "tty", "ptmx", "fd", "stdin",
    ] {
        assert!(
            output.lines().any(|line| line == name),
            "{name} in {output}"
        );
    }
    let root = output
        .lines()
        .find(|line| line.split(' ').nth(4) == Some("/"))
        .unwrap();
    assert!(root.contains("nodev"), "{root}");
    // Checked here because a user namespace refuses to write them anyway.
    for path in [
        "/proc/bus",
        "/proc/fs",
        "/proc/irq",
        "/proc/sys",
        "/proc/sysrq-trigger",
        "/sys",
    ] {
        let options = output
            .lines()
            .find(|line| line.split(' ').nth(4) == Some(path))
            .and_then(|line| line.split(' ').nth(5))
            .unwrap_or_default();
        assert!(options.starts_with("ro,"), "{path}: {options:?}");
    }
    // The cgroup of the container is the root of what it can see.
    assert!(output.lines().any(|line| line == "0::/"), "{output}");
}

/// An image cannot lead the mounts of rocker to the host.
pub fn symlinks_of_the_image_stay_inside(rocker: &Rocker) {
    let hostile = Layer::new()
        .symlink("proc", "/etc/../../../../elsewhere")
        .dir("elsewhere")
        .symlink("sys", "/../../sys-target")
        .dir("sys-target")
        .finish();
    let config = json!({"Env": ["PATH=/bin"]});
    let layers = [super::container::tools_layer(), hostile];
    let image = rocker.image("hostile", config, &layers);
    let script = "cat /elsewhere/self/comm; ls /sys-target";
    let output = rocker
        .rocker(&["run", "--rm", &image, "sh", "-c", script])
        .ok();
    assert!(output.starts_with("cat\n"), "{output}");
    assert!(output.lines().any(|line| line == "kernel"), "{output}");

    // Leads nowhere, and there is nothing to create instead.
    let dangling = Layer::new().symlink("proc", "/nowhere").finish();
    let layers = [super::container::tools_layer(), dangling];
    let image = rocker.image("dangling", json!({}), &layers);
    let ran = rocker.rocker(&["run", "--rm", &image, "/bin/sh"]);
    assert_eq!(ran.code, Some(125), "{ran:?}");
    assert!(ran.stderr.contains("/proc"), "{ran:?}");
}

/// The working directory must not be a way out through an open file.
pub fn the_working_directory_is_inside(rocker: &Rocker) {
    let image = rocker.tools();
    for number in 3..16 {
        let path = format!("/proc/self/fd/{number}");
        let ran = rocker.rocker(&["run", "--rm", "-w", &path, &image, "ls", "/bin"]);
        assert_eq!(ran.code, Some(125), "{path}: {ran:?}");
    }
    // A program cannot be overwritten through its own process either.
    let script = "ls -l /proc/1/fd /proc/self/fd | cat";
    let output = rocker
        .rocker(&["run", "--rm", &image, "sh", "-c", script])
        .ok();
    assert!(!output.contains("rocker"), "{output}");
}

/// AC-005-4
pub fn containers_can_be_started_at_the_same_time(rocker: &Rocker) {
    let image = rocker.tools();
    let mut started: Vec<_> = (0..5)
        .map(|_| rocker.start(&["run", &image, "sh", "-c", "echo hi; exit 4"]))
        .collect();
    for run in &mut started {
        assert_eq!(run.line(), "hi");
        assert_eq!(run.wait(Duration::from_secs(20)), Some(4));
    }
    let ids = rocker.containers();
    assert_eq!(ids.len(), 5);
    for id in ids {
        assert_eq!(rocker.state(&id)["status"], "exited");
    }
}

/// The same layer twice is refused by the kernel but allowed in images.
pub fn a_layer_may_occur_twice(rocker: &Rocker) {
    let marker = |text: &str| Layer::new().file("marker", text).finish();
    let layers = [
        super::container::tools_layer(),
        marker("a"),
        marker("b"),
        marker("a"),
    ];
    let image = rocker.image("twice", json!({"Env": ["PATH=/bin"]}), &layers);
    let output = rocker
        .rocker(&["run", "--rm", &image, "cat", "/marker"])
        .ok();
    assert_eq!(output, "a");
}

/// The root directory looks like the one of the image.
pub fn the_root_directory_keeps_its_mode(rocker: &Rocker) {
    let root = header(tar::EntryType::Directory, "./", "", 0, 0o1711);
    let layers = [
        super::container::tools_layer(),
        Layer::new().raw(&root, b"").finish(),
    ];
    let image = rocker.image("mode", json!({"Env": ["PATH=/bin"]}), &layers);
    let output = rocker
        .rocker(&["run", "--rm", &image, "ls", "-ld", "/"])
        .ok();
    assert!(output.starts_with("drwx--x--t"), "{output}");
}
