//! What builds have to do. Every scenario runs both without root, in a user
//! namespace, and with root.

use std::fs;
use std::os::unix::fs::symlink;
use std::time::Duration;

use rocker::Privilege;
use rustix::process::Signal;
use serde_json::json;

use super::container::{Ran, Rocker, eventually, tools_layer};
use super::layer::Layer;
use super::list;

/// Turns every scenario into a test with the given attribute.
macro_rules! test_builds {
    ($mode:expr, $attribute:tt) => {
        $crate::common::builds::test_builds! { $mode, $attribute:
            a_dockerfile_becomes_an_image,
            a_built_image_can_be_a_base,
            a_failed_step_changes_nothing,
            mistakes_are_found_before_the_pull,
            a_dockerfile_has_to_exist,
            another_dockerfile_can_be_used,
            the_base_image_is_pulled,
            build_arguments_only_exist_during_the_build,
            directories_are_merged,
            files_get_the_right_place,
            modes_can_be_changed,
            ignored_files_stay_out,
            files_outside_the_context_stay_out,
            missing_sources_are_named,
            patterns_may_match_nothing,
            symlinks_are_followed_when_they_are_the_destination,
            new_directories_get_the_mode_too,
            the_later_of_arg_and_env_wins,
            an_empty_working_directory_changes_nothing,
            symlinks_of_the_image_stay_inside_when_copying,
            deleted_files_are_only_gone_in_the_new_image,
            the_shell_can_be_changed,
            volumes_and_health_checks_are_recorded_with_a_warning,
            a_shell_entrypoint_ignores_arguments,
            all_metadata_can_be_inspected,
            containers_can_be_inspected,
            layers_hold_nothing_but_changes,
            a_signal_stops_a_build,
            a_killed_build_leaves_nothing_behind,
            the_base_image_can_be_removed_during_a_build,
            triggers_of_the_base_image_are_refused,
            commands_have_no_network_yet,
        }
    };
    ($mode:expr, $attribute:tt: $($name:ident,)*) => {$(
        #[test]
        # $attribute
        fn $name() {
            $crate::common::builds::$name(&$crate::common::container::Rocker::new($mode));
        }
    )*};
}
pub(crate) use test_builds;

/// Checks that a build has failed and returns what it said.
#[track_caller]
fn failed(ran: Ran) -> String {
    assert_eq!(ran.code, Some(1), "{ran:?}");
    ran.stderr
}

/// Owner that a file gets, if the kernel allows it.
fn owner(rocker: &Rocker, owner: &'static str) -> &'static str {
    match rocker.mode {
        Privilege::Root => owner,
        Privilege::Unprivileged => "0:0",
    }
}

/// AC-006-1, AC-006-4, AC-007-1, AC-007-2 and AC-008-1 with a base image that
/// needs no network
pub fn a_dockerfile_becomes_an_image(rocker: &Rocker) {
    let tools = rocker.tools();
    let repository = tools.strip_suffix(":1").unwrap();
    let dockerfile = format!(
        r#"ARG TOOLS_VERSION=1
FROM {repository}:${{TOOLS_VERSION}}
ARG APP_VERSION=dev
ENV APP_VERSION=${{APP_VERSION}}
LABEL org.opencontainers.image.title="rocker-hello"
WORKDIR /srv/www
RUN echo building \
 && echo to stderr >&2
COPY --chown=app:app public/ ./
RUN echo "version=${{APP_VERSION}}" > version.txt
EXPOSE 8080
ENTRYPOINT ["cat"]
CMD ["version.txt", "index.html"]
"#
    );
    // The group of the reference file has the name of the user.
    let dockerfile = dockerfile.replace("app:app", "app:extra");
    let files = [
        (".dockerignore", "public/*.secret"),
        ("public/index.html", "hello rocker"),
        ("public/token.secret", "secret"),
    ];
    let ran = rocker.build_with(&dockerfile, &files, &[]);
    assert_eq!(ran.stderr, "to stderr\n", "{ran:?}");
    let output = ran.ok();
    let steps: Vec<&str> = output.lines().filter(|l| l.starts_with('[')).collect();
    assert_eq!(steps.len(), 11, "{output}");
    assert_eq!(steps[5], "[6/11] RUN echo building  && echo to stderr >&2");
    // Shown where it happens.
    assert!(output.contains(">&2\nbuilding\n[7/11] COPY"), "{output}");

    let images = rocker.rocker(&["images"]).ok();
    assert!(
        images.lines().any(|line| line.starts_with("app ")),
        "{images}"
    );
    let run = ["run", "--rm", "app:1"];
    assert_eq!(rocker.rocker(&run).ok(), "version=dev\nhello rocker");
    let listed = rocker.shell("pwd; stat -c '%n %u:%g' *").ok();
    let owner = owner(rocker, "1000:1500");
    let expected = format!("/srv/www\nindex.html {owner}\nversion.txt 0:0\n");
    assert_eq!(listed, expected);

    let options = ["--build-arg", "APP_VERSION=2.0"];
    rocker.build_with(&dockerfile, &files, &options).ok();
    assert_eq!(rocker.rocker(&run).ok(), "version=2.0\nhello rocker");
    // The image that had the name before is still there.
    let images = rocker.rocker(&["images"]).ok();
    assert!(images.contains("<none>"), "{images}");
    assert!(list(&rocker.root().join("tmp")).is_empty());
}

/// AC-006-6
pub fn a_built_image_can_be_a_base(rocker: &Rocker) {
    let tools = rocker.tools();
    rocker
        .build(&format!("FROM {tools}\nENV A=1\nRUN echo one > /one"))
        .ok();
    // The name would lead to Docker Hub, which tests must not use.
    let context = rocker.context(&[("Dockerfile", "FROM app:1\nRUN echo $A > /two")]);
    let args = ["build", "-t", "b:1", "-t", "c", context.to_str().unwrap()];
    let output = rocker.rocker(&args).ok();
    assert!(!output.contains("Pulling"), "{output}");
    for name in ["b:1", "c:latest"] {
        assert!(output.contains(&format!("Tagged {name}\n")), "{output}");
        let command = ["run", "--rm", name, "cat", "/one", "/two"];
        assert_eq!(rocker.rocker(&command).ok(), "one\n1\n");
    }
}

/// AC-006-3
pub fn a_failed_step_changes_nothing(rocker: &Rocker) {
    let tools = rocker.tools();
    rocker
        .build(&format!("FROM {tools}\nRUN echo old > /x"))
        .ok();
    let before = rocker.inspect("app:1");
    let layers = list(&rocker.root().join("layers"));

    let ran = rocker.build(&format!("FROM {tools}\nRUN echo new > /x\n\nRUN exit 3"));
    let message = failed(ran);
    assert!(
        message.contains("Dockerfile:4: RUN exit 3: the command failed with exit code 3"),
        "{message}"
    );
    let message = failed(rocker.build(&format!("FROM {tools}\nRUN [\"nope\"]")));
    assert!(message.contains("Dockerfile:2: "), "{message}");
    assert!(message.contains("\"nope\" not found"), "{message}");

    assert_eq!(rocker.inspect("app:1"), before);
    assert_eq!(list(&rocker.root().join("layers")), layers);
    assert!(list(&rocker.root().join("tmp")).is_empty());
}

/// AC-010-1, AC-010-2 and AC-010-3
pub fn mistakes_are_found_before_the_pull(rocker: &Rocker) {
    let base = rocker.registry.reference("missing:1");
    let dockerfile = format!("FROM {base}\nRUN echo ran\nRUNN x\nCOPY --link a b\n");
    let ran = rocker.build(&dockerfile);
    assert_eq!(ran.stdout, "", "{ran:?}");
    let message = failed(ran);
    assert!(message.contains("Dockerfile:3: unknown instruction RUNN\n"));
    assert!(message.contains("Dockerfile:4: COPY --link is not supported"));

    for option in [["-t", "a@sha256:x"], ["--build-arg", "=x"]] {
        let ran = rocker.build_with("FROM x", &[], &option);
        assert_eq!((ran.code, ran.stdout.as_str()), (Some(1), ""), "{ran:?}");
    }
    assert_eq!(rocker.rocker(&["build"]).code, Some(125));
}

/// AC-006-5
pub fn a_dockerfile_has_to_exist(rocker: &Rocker) {
    let empty = rocker.context(&[("x", "")]);
    let message = failed(rocker.build_context(&empty, &[]));
    assert!(message.contains("cannot read the Dockerfile"), "{message}");
    for (content, part) in [("", "no instructions"), ("ARG A=1\n", "no FROM")] {
        let message = failed(rocker.build(content));
        assert!(message.contains(part), "{message}");
    }
    let message = failed(rocker.build_context(&empty.join("x"), &["-f", "Cargo.toml"]));
    assert!(!message.is_empty());
}

/// AC-006-2
pub fn another_dockerfile_can_be_used(rocker: &Rocker) {
    let tools = rocker.tools();
    let other = format!("FROM {tools}\nCOPY x /x\nRUN exit $(cat /x)");
    let context = rocker.context(&[("x", "3"), ("sub/other", &other)]);
    let file = context.join("sub/other");
    let message = failed(rocker.build_context(&context, &["-f", file.to_str().unwrap()]));
    assert!(message.contains("other:3: "), "{message}");
}

pub fn the_base_image_is_pulled(rocker: &Rocker) {
    let config = json!({"Cmd": ["sh"], "Env": ["PATH=/bin"]});
    rocker
        .registry
        .publish_config("remote", "1", &[tools_layer()], config);
    let base = rocker.registry.reference("remote:1");
    let output = rocker.build(&format!("FROM {base}\nRUN echo hi")).ok();
    assert!(output.contains("Pulling "), "{output}");
    assert!(output.contains("RUN echo hi\nhi\n"), "{output}");

    let missing = rocker.registry.reference("missing:1");
    let message = failed(rocker.build(&format!("\nFROM {missing}")));
    assert!(message.contains("Dockerfile:2: FROM "), "{message}");
}

/// AC-007-3, AC-007-4, AC-007-5 and AC-007-22
pub fn build_arguments_only_exist_during_the_build(rocker: &Rocker) {
    let tools = rocker.tools();
    let dockerfile = format!(
        "ARG OUTER=x\nFROM {tools}\nARG A=1 B=2\nARG TARGETARCH\nENV B=env\n\
         RUN echo \"[$OUTER] $A $B $TARGETARCH\" > /args"
    );
    let options = ["--build-arg", "NOPE=1", "--build-arg", "B=given"];
    let ran = rocker.build_with(&dockerfile, &[], &options);
    assert!(
        ran.stderr.contains("--build-arg NOPE is not used"),
        "{ran:?}"
    );
    ran.ok();
    let output = rocker.shell("cat /args; echo \"[$A] $B\"").ok();
    assert_eq!(output, "[] 1 env amd64\n[] env\n");
}

/// AC-007-6 and AC-007-7
pub fn directories_are_merged(rocker: &Rocker) {
    let tools = rocker.tools();
    let dockerfile = format!(
        "FROM {tools}\nRUN mkdir -p /dst/sub && echo old > /dst/same && echo kept > /dst/sub/kept \
         && chmod 700 /dst/sub\nCOPY dir/ /dst/\nCOPY dir /plain\nWORKDIR /a\nWORKDIR b\nCOPY dir ."
    );
    let files = [
        ("dir/same", "new"),
        ("dir/sub/new", "new"),
        ("dir/.dot", ""),
    ];
    rocker.build_with(&dockerfile, &files, &[]).ok();
    let script = "cat same sub/kept sub/new; stat -c %a sub; echo $(ls -A /plain /a/b)";
    let output = rocker.shell(&format!("cd /dst; {script}")).ok();
    assert_eq!(
        output,
        "newkept\nnew700\n/a/b: .dot same sub /plain: .dot same sub\n"
    );
}

/// AC-007-8, AC-007-9 and AC-007-10
pub fn files_get_the_right_place(rocker: &Rocker) {
    let tools = rocker.tools();
    let dockerfile = format!(
        "FROM {tools}\nUSER app\nCOPY f /x\nCOPY f /y/\nCOPY f g* /new/dir/\nCOPY f /etc\n\
         COPY link /links/\nCOPY f /x"
    );
    let files = [
        ("Dockerfile", dockerfile.as_str()),
        ("f", "f"),
        ("g1", ""),
        ("g2", ""),
    ];
    let context = rocker.context(&files);
    symlink("f", context.join("link")).unwrap();
    rocker.build_context(&context, &[]).ok();
    let script = "stat -c '%n %F %u:%g' /x /y /y/f /new/dir/* /etc/f /links/link";
    let expected = "/x regular file 0:0\n/y directory 0:0\n/y/f regular file 0:0\n\
                    /new/dir/f regular file 0:0\n/new/dir/g1 regular empty file 0:0\n\
                    /new/dir/g2 regular empty file 0:0\n/etc/f regular file 0:0\n\
                    /links/link regular file 0:0\n";
    assert_eq!(rocker.shell(script).ok(), expected);

    for sources in ["f g1", "g*"] {
        let dockerfile = format!("FROM {tools}\nCOPY {sources} /x");
        let ran = rocker.build_with(&dockerfile, &files[1..], &[]);
        let message = failed(ran);
        assert!(message.contains("Dockerfile:2: "), "{message}");
        assert!(message.contains("has to end with /"), "{message}");
    }
}

/// AC-007-17
pub fn modes_can_be_changed(rocker: &Rocker) {
    let tools = rocker.tools();
    let dockerfile = format!(
        "FROM {tools}\nCOPY --chmod=750 f /exact\nCOPY --chmod=u=rwX,go=rX dir /dir\nCOPY f /same"
    );
    let files = [
        ("Dockerfile", dockerfile.as_str()),
        ("f", ""),
        ("dir/sub/file", ""),
    ];
    let context = rocker.context(&files);
    for (path, mode) in [("f", 0o604), ("dir/sub", 0o700), ("dir/sub/file", 0o600)] {
        let mode = std::os::unix::fs::PermissionsExt::from_mode(mode);
        fs::set_permissions(context.join(path), mode).unwrap();
    }
    rocker.build_context(&context, &[]).ok();
    let output = rocker.shell("stat -c %a /exact /dir/sub /dir/sub/file /same");
    assert_eq!(output.ok(), "750\n755\n644\n604\n");
}

/// AC-008-2, AC-008-3 and AC-008-6
pub fn ignored_files_stay_out(rocker: &Rocker) {
    let tools = rocker.tools();
    let ignore = "# *\n\n*.md\n!README.md\n**/tmp\nDockerfile\n.dockerignore\n";
    let files = [
        (".dockerignore", ignore),
        ("README.md", ""),
        ("other.md", ""),
        ("tmp/x", ""),
        ("a/b/tmp", ""),
        ("a/keep.md", ""),
    ];
    let dockerfile = format!("FROM {tools}\nCOPY . /src/");
    rocker.build_with(&dockerfile, &files, &[]).ok();
    let output = rocker.shell("cd /src; echo $(ls -A) / $(ls -A a a/b)").ok();
    assert_eq!(output, "README.md a / a: b keep.md a/b:\n");
}

/// AC-008-4
pub fn files_outside_the_context_stay_out(rocker: &Rocker) {
    let tools = rocker.tools();
    let secret = "content that must not be copied";
    let build = |instruction: &str| {
        let dockerfile = format!("FROM {tools}\n{instruction}");
        let context = rocker.context(&[("Dockerfile", &dockerfile), ("in", "")]);
        let outside = context.parent().unwrap().join("outside");
        fs::write(&outside, secret).unwrap();
        symlink("../outside", context.join("link")).unwrap();
        symlink(&outside, context.join("absolute")).unwrap();
        symlink("..", context.join("up")).unwrap();
        rocker.build_context(&context, &[])
    };
    for instruction in [
        "COPY ../outside /x",
        "COPY in/../../outside /x",
        "COPY link /x",
        "COPY absolute /x",
        "COPY up/outside /x",
    ] {
        let message = failed(build(instruction));
        assert!(message.contains("Dockerfile:2: "), "{message}");
        assert!(message.contains("is not in the build context"), "{message}");
    }
    let ran = build("COPY up/out* /x/\nCOPY link* absolut* /x/");
    assert_eq!(ran.stderr.matches("matches no files").count(), 3, "{ran:?}");
    ran.ok();
    assert_eq!(rocker.shell("ls /x || echo nothing").ok(), "nothing\n");
    // Symlinks below a directory stay symlinks, and lead nowhere in the image.
    build("COPY . /x\nCOPY up/ /y").ok();
    let output = rocker.shell("readlink /x/link /y/up; cat /x/link || echo missing");
    assert_eq!(output.ok(), "../outside\n..\nmissing\n");
    let layers = rocker.root().join("layers");
    let found = std::process::Command::new("grep")
        .args(["-rlF", secret])
        .arg(layers)
        .output()
        .unwrap();
    assert!(found.stdout.is_empty(), "{found:?}");
}

/// AC-008-5
pub fn missing_sources_are_named(rocker: &Rocker) {
    let tools = rocker.tools();
    for source in ["nope", "ignored"] {
        let dockerfile = format!("FROM {tools}\n\nCOPY {source} /x");
        let files = [(".dockerignore", "ignored"), ("ignored", "")];
        let message = failed(rocker.build_with(&dockerfile, &files, &[]));
        let expected = format!("Dockerfile:3: COPY {source} /x: \"{source}\" is not in");
        assert!(message.contains(&expected), "{message}");
    }
    let dockerfile = format!("FROM {tools}\nCOPY --chown=nobody Dockerfile /x");
    let message = failed(rocker.build(&dockerfile));
    assert!(message.contains("user \"nobody\""), "{message}");
}

/// An image can hold symlinks that would lead to the host.
pub fn symlinks_of_the_image_stay_inside_when_copying(rocker: &Rocker) {
    let host = tempfile::tempdir().unwrap();
    let victim = host.path().to_str().unwrap();
    let layer = Layer::new()
        .symlink("absolute", victim)
        .symlink("relative", &format!("../../../../..{victim}"))
        .symlink("file", &format!("{victim}/file"))
        .finish();
    let image = rocker.image(
        "evil",
        json!({"Env": ["PATH=/bin"]}),
        &[tools_layer(), layer],
    );
    let dockerfile = format!(
        "FROM {image}\nCOPY Dockerfile /absolute/\n\
         COPY Dockerfile /relative/two\nCOPY Dockerfile /file\nWORKDIR /absolute/sub"
    );
    rocker.build(&dockerfile).ok();
    assert!(list(host.path()).is_empty());
    let output = rocker.shell(&format!("echo $(ls {victim}); stat -c %F /file"));
    assert_eq!(output.ok(), "Dockerfile file sub two\nsymbolic link\n");
}

/// Files that are optional are often copied like this.
pub fn patterns_may_match_nothing(rocker: &Rocker) {
    let tools = rocker.tools();
    let dockerfile =
        format!("FROM {tools}\nCOPY *.none /none/\nCOPY f *.none i* /some/\nCOPY *.none /none");
    let files = [(".dockerignore", "ignored"), ("ignored", ""), ("f", "")];
    let ran = rocker.build_with(&dockerfile, &files, &[]);
    for (line, pattern) in [(2, "*.none"), (3, "*.none"), (3, "i*"), (4, "*.none")] {
        let warning = format!("warning: Dockerfile:{line}: \"{pattern}\" matches no files");
        assert!(ran.stderr.contains(&warning), "{ran:?}");
    }
    ran.ok();
    let output = rocker.shell("ls /some; ls /none || echo missing").ok();
    assert_eq!(output, "f\nmissing\n");
}

/// Only what the instruction names is followed, not what is copied below it.
pub fn symlinks_are_followed_when_they_are_the_destination(rocker: &Rocker) {
    let links = Layer::new()
        .symlink("absolute", "/real/file")
        .dir("k")
        .symlink("k/up", "../../../real/other")
        .symlink("k/n", "/t")
        .symlink("dangling", "/new/dir/file")
        .symlink("directory", "/made")
        .symlink("loop", "loop")
        .finish();
    let config = json!({"Env": ["PATH=/bin"]});
    let image = rocker.image("links", config, &[tools_layer(), links]);
    let dockerfile = format!(
        "FROM {image}\nRUN mkdir /real && echo old > /real/file && echo old > /t\nCOPY f /absolute\nCOPY f /k/up\nCOPY f /dangling\n\
         COPY f /directory/\nCOPY dir/ /k/\nCOPY f /k/"
    );
    let files = [("f", "new\n"), ("dir/n", "n\n")];
    rocker.build_with(&dockerfile, &files, &[]).ok();
    let script = "cat /real/file /real/other /new/dir/file /made/f /t /k/n; \
                  readlink /absolute /k/up /dangling /directory; stat -c %F /k/n";
    assert_eq!(
        rocker.shell(script).ok(),
        "new\nnew\nnew\nnew\nold\nn\n/real/file\n../../../real/other\n/new/dir/file\n/made\n\
         regular file\n"
    );
    let dockerfile = format!("FROM {image}\nCOPY f /loop");
    let message = failed(rocker.build_with(&dockerfile, &files, &[]));
    assert!(message.contains("Dockerfile:2: "), "{message}");
    assert!(
        message.contains("Too many levels of symbolic links"),
        "{message}"
    );
}

pub fn new_directories_get_the_mode_too(rocker: &Rocker) {
    let tools = rocker.tools();
    let dockerfile = format!(
        "FROM {tools}\nRUN mkdir /old\nCOPY --chmod=700 dir /new\nCOPY --chmod=1710 f /deep/er/\n\
         COPY --chmod=700 f /old/er/f\nCOPY --chmod=go-rwx dir /symbolic\nCOPY f /plain/f"
    );
    let files = [("f", ""), ("dir/sub/f", "")];
    rocker.build_with(&dockerfile, &files, &[]).ok();
    let script = "stat -c '%n %a' /new /new/sub /deep /deep/er /deep/er/f /old /old/er \
                  /symbolic /symbolic/sub /plain";
    let expected = "/new 700\n/new/sub 700\n/deep 710\n/deep/er 710\n/deep/er/f 1710\n/old 755\n\
                    /old/er 700\n/symbolic 755\n/symbolic/sub 700\n/plain 755\n";
    assert_eq!(rocker.shell(script).ok(), expected);
}

/// The environment of a container only has the value of `ENV`.
pub fn the_later_of_arg_and_env_wins(rocker: &Rocker) {
    let tools = rocker.tools();
    let dockerfile = format!(
        "FROM {tools}\nENV V=env\nARG V=late\nRUN echo \"$V\" > /v\nLABEL v=$V\nARG W=arg\n\
         ENV W=env\nRUN echo \"$W\" >> /v"
    );
    for (options, expected) in [(&[][..], "late"), (&["--build-arg", "V=cli"], "cli")] {
        rocker.build_with(&dockerfile, &[], options).ok();
        assert_eq!(rocker.inspect("app:1")["Config"]["Labels"]["v"], expected);
        let output = rocker.shell("cat /v; echo $V $W").ok();
        assert_eq!(output, format!("{expected}\nenv\nenv env\n"));
    }
}

pub fn an_empty_working_directory_changes_nothing(rocker: &Rocker) {
    let tools = rocker.tools();
    let ran = rocker.build(&format!("FROM {tools}\nWORKDIR /a\nWORKDIR $none"));
    let warning = "Dockerfile:3: WORKDIR is empty and stays /a";
    assert!(ran.stderr.contains(warning), "{ran:?}");
    ran.ok();
    assert_eq!(rocker.shell("pwd").ok(), "/a\n");
    rocker.build(&format!("FROM {tools}\nWORKDIR $none")).ok();
    assert_eq!(rocker.shell("pwd").ok(), "/\n");
}

/// AC-007-13
pub fn deleted_files_are_only_gone_in_the_new_image(rocker: &Rocker) {
    let tools = rocker.tools();
    let dockerfile = format!(
        "FROM {tools}\nRUN rm /etc/group\nRUN echo x > /tmpfile\nRUN rm /tmpfile && \
         mkdir /d && echo a > /d/a\nRUN rm -r /d && mkdir /d && echo b > /d/b"
    );
    rocker.build(&dockerfile).ok();
    let output = rocker.shell("ls /etc /d; ls /tmpfile || echo gone").ok();
    assert_eq!(output, "/d:\nb\n\n/etc:\npasswd\ngone\n");
    let base = rocker.rocker(&["run", "--rm", &tools, "ls", "/etc"]);
    assert_eq!(base.ok(), "group\npasswd\n");
}

/// AC-007-14 and AC-007-15
pub fn the_shell_can_be_changed(rocker: &Rocker) {
    let tools = rocker.tools();
    rocker.build(&format!("FROM {tools}\nRUN false; true")).ok();
    let shell = r#"SHELL ["/bin/sh", "-ec"]"#;
    let message = failed(rocker.build(&format!("FROM {tools}\n{shell}\nRUN false; true")));
    assert!(message.contains("Dockerfile:3: "), "{message}");
    rocker
        .build(&format!("FROM {tools}\n{shell}\nCMD echo a; false; echo b"))
        .ok();
    let ran = rocker.rocker(&["run", "--rm", "app:1"]);
    assert_eq!((ran.code, ran.stdout.as_str()), (Some(1), "a\n"));
    let message = failed(rocker.build(&format!("FROM {tools}\nSHELL /bin/sh")));
    assert!(message.contains("Dockerfile:2: "), "{message}");
}

/// AC-007-19 and AC-010-5
pub fn volumes_and_health_checks_are_recorded_with_a_warning(rocker: &Rocker) {
    let tools = rocker.tools();
    let dockerfile = format!(
        "FROM {tools}\nVOLUME /data\nRUN mkdir /data && echo x > /data/f\nHEALTHCHECK CMD x"
    );
    let ran = rocker.build(&dockerfile);
    let warnings = |ran: &Ran| {
        ["VOLUME", "HEALTHCHECK"].map(|name| {
            let text = format!("warning: {name} is recorded in the image but not yet effective");
            ran.stderr.matches(&text).count()
        })
    };
    assert_eq!(warnings(&ran), [1, 1], "{ran:?}");
    ran.ok();
    let ran = rocker.shell("cat /data/f; exit 7");
    assert_eq!(warnings(&ran), [1, 1], "{ran:?}");
    assert_eq!((ran.code, ran.stdout.as_str()), (Some(7), "x\n"));

    // Also for images that were pulled.
    let config = json!({"Env": ["PATH=/bin"], "Volumes": {"/v": {}}});
    let pulled = rocker.image("volumes", config, &[tools_layer()]);
    let ran = rocker.rocker(&["run", "--rm", &pulled, "id", "-u"]);
    assert_eq!(warnings(&ran), [1, 0], "{ran:?}");
    assert_eq!(ran.ok(), "0\n");
    let ran = rocker.build(&format!("FROM {pulled}\nHEALTHCHECK NONE"));
    assert_eq!(warnings(&ran), [1, 0], "{ran:?}");
}

/// AC-007-11 and AC-007-12
pub fn a_shell_entrypoint_ignores_arguments(rocker: &Rocker) {
    let tools = rocker.tools();
    let dockerfile = format!("FROM {tools}\nENTRYPOINT echo entry\nCMD [\"cmd\"]");
    rocker.build(&dockerfile).ok();
    for args in [
        &["run", "--rm", "app:1"][..],
        &["run", "--rm", "app:1", "x"],
    ] {
        assert_eq!(rocker.rocker(args).ok(), "entry\n");
    }
    let dockerfile = format!(
        "FROM {tools}\nENTRYPOINT [\"no\"]\nENTRYPOINT [\"cat\"]\nCMD [\"no\"]\nCMD [\"/one\"]\nRUN echo 1 > /one"
    );
    rocker.build(&dockerfile).ok();
    assert_eq!(rocker.rocker(&["run", "--rm", "app:1"]).ok(), "1\n");
}

/// AC-007-16, AC-007-18, AC-007-20, AC-007-21 and AC-025-1
pub fn all_metadata_can_be_inspected(rocker: &Rocker) {
    let tools = rocker.tools();
    let dockerfile = format!(
        "FROM {tools}\nMAINTAINER somebody\nENV A=1\nUSER app\nWORKDIR /w\nEXPOSE 80 53/udp\n\
         LABEL a=b\nVOLUME [\"/v\"]\nVOLUME /w /x\nSTOPSIGNAL SIGINT\nHEALTHCHECK CMD old\n\
         HEALTHCHECK --interval=5s CMD [\"new\"]\nSHELL [\"/bin/sh\", \"-ec\"]\nENTRYPOINT [\"e\"]\nCMD c"
    );
    let ran = rocker.build(&dockerfile);
    assert!(
        ran.stderr
            .contains("Dockerfile:2: MAINTAINER is deprecated")
    );
    ran.ok();
    let image = rocker.inspect("app:1");
    assert_eq!(image["Author"], "somebody");
    assert_eq!(image["RepoTags"], json!(["app:1"]));
    assert_eq!(
        image["Config"],
        json!({
            "Env": ["PATH=/bin", "A=1"],
            "User": "app",
            "WorkingDir": "/w",
            "ExposedPorts": {"80/tcp": {}, "53/udp": {}},
            "Labels": {"a": "b"},
            "Volumes": {"/v": {}, "/w": {}, "/x": {}},
            "StopSignal": "SIGINT",
            "Healthcheck": {"Test": ["CMD", "new"], "Interval": 5_000_000_000_u64},
            "Shell": ["/bin/sh", "-ec"],
            "Entrypoint": ["e"],
            "Cmd": ["/bin/sh", "-ec", "c"],
        })
    );
    let id = image["Id"].as_str().unwrap();
    assert_eq!(rocker.inspect(&id["sha256:".len()..][..12]), image);

    let config = json!({"OnBuild": ["RUN x"], "Env": null, "Labels": {}});
    let pulled = rocker.image("triggers", config, &[tools_layer()]);
    let image = rocker.inspect(&pulled);
    assert_eq!(image["Config"], json!({"OnBuild": ["RUN x"]}));
    assert_eq!(image.get("Author"), None);

    for line in ["STOPSIGNAL NOPE", "HEALTHCHECK --interval=abc CMD x"] {
        let message = failed(rocker.build(&format!("FROM {tools}\n{line}")));
        assert!(message.contains("Dockerfile:2: "), "{message}");
    }
}

/// AC-025-2
pub fn containers_can_be_inspected(rocker: &Rocker) {
    let tools = rocker.tools();
    let ran = rocker.rocker(&["run", "--name", "box", &tools, "sh", "-c", "exit 4"]);
    assert_eq!(ran.code, Some(4));
    let container = rocker.inspect("box");
    assert_eq!(container["Id"], rocker.containers()[0]);
    assert_eq!(container["Name"], "box");
    assert_eq!(container["Config"]["Image"], tools);
    assert_eq!(container["Image"], rocker.inspect(&tools)["Id"]);
    assert_eq!(container["State"]["Status"], "exited");
    assert_eq!(container["State"]["ExitCode"], 4);

    let mut running = rocker.start(&[
        "run",
        "--name",
        "live",
        &tools,
        "sh",
        "-c",
        "echo up; sleep 60",
    ]);
    running.line();
    let state = &rocker.inspect("live")["State"];
    assert_eq!(state["Status"], "running");
    assert_eq!(state.get("ExitCode"), None);

    let ran = rocker.rocker(&["inspect", "nope", "box"]);
    assert_eq!(ran.code, Some(1));
    assert!(ran.stderr.contains("no such container or image: nope"));
    let found: serde_json::Value = serde_json::from_str(&ran.stdout).unwrap();
    assert_eq!(found.as_array().unwrap().len(), 1);
}

/// Mount points and marks of overlayfs do not belong to an image.
pub fn layers_hold_nothing_but_changes(rocker: &Rocker) {
    let tools = rocker.tools();
    let base = list(&rocker.root().join("layers"));
    let dockerfile = format!(
        "FROM {tools}\nRUN true\nWORKDIR /etc\nRUN echo x > /etc/new && chmod 711 /\nCOPY f /dev/f"
    );
    rocker.build_with(&dockerfile, &[("f", "")], &[]).ok();
    let image = rocker.inspect("app:1");
    let layers = image["RootFS"]["Layers"].as_array().unwrap();
    // Neither `true` nor an existing directory changes anything.
    assert_eq!(layers.len(), 3);
    assert_eq!(layers[0], format!("sha256:{}", base[0]));
    let content = |layer: &serde_json::Value| {
        let hex = layer.as_str().unwrap().trim_start_matches("sha256:");
        rocker.root().join("layers").join(hex).join("diff")
    };
    assert_eq!(list(&content(&layers[1])), ["etc"]);
    assert_eq!(list(&content(&layers[1]).join("etc")), ["new"]);
    assert_eq!(list(&content(&layers[2])), ["dev"]);
    let mut names = [0_u8; 256];
    let etc = content(&layers[1]).join("etc");
    let length = rustix::fs::llistxattr(&etc, &mut names[..]).unwrap();
    assert_eq!(length, 0, "{}", String::from_utf8_lossy(&names));
    assert_eq!(rocker.shell("stat -c %a /").ok(), "711\n");
}

/// Reads lines until the given one.
fn wait_for(build: &mut super::container::Started, line: &str) {
    while build.line() != line {}
}

fn start_build(rocker: &Rocker, dockerfile: &str) -> super::container::Started {
    let context = rocker.context(&[("Dockerfile", dockerfile)]);
    rocker.start(&["build", "-t", "app:1", context.to_str().unwrap()])
}

pub fn a_signal_stops_a_build(rocker: &Rocker) {
    let tools = rocker.tools();
    rocker
        .build(&format!("FROM {tools}\nRUN echo old > /x"))
        .ok();
    let layers = list(&rocker.root().join("layers"));
    for (signal, code) in [(Signal::INT, 130), (Signal::TERM, 143), (Signal::HUP, 129)] {
        // The command does not react to signals itself.
        let dockerfile = format!(
            "FROM {tools}\nRUN echo new > /x\n\
             RUN trap '' INT TERM HUP; echo ready; while :; do sleep 1; done"
        );
        let mut build = start_build(rocker, &dockerfile);
        wait_for(&mut build, "ready");
        build.signal(signal);
        assert_eq!(build.wait(Duration::from_secs(5)), Some(code));
        assert!(list(&rocker.root().join("tmp")).is_empty());
    }
    assert_eq!(rocker.shell("cat /x").ok(), "old\n");
    assert_eq!(list(&rocker.root().join("layers")), layers);
}

pub fn a_killed_build_leaves_nothing_behind(rocker: &Rocker) {
    let tools = rocker.tools();
    let mut build = start_build(rocker, &format!("FROM {tools}\nRUN echo ready; sleep 60"));
    wait_for(&mut build, "ready");
    let tmp = rocker.root().join("tmp");
    let name = list(&tmp).remove(0);
    let cgroup = std::path::Path::new("/sys/fs/cgroup/rocker").join(format!("build-{name}"));
    assert_eq!(cgroup.exists(), rocker.mode == Privilege::Root);
    build.signal(Signal::KILL);
    build.wait(Duration::from_secs(5));
    // The lock is held until the container has ended too.
    eventually("the next command tidies up", || {
        rocker.rocker(&["images"]).ok();
        list(&tmp).is_empty()
    });
    assert!(!cgroup.exists());
}

pub fn the_base_image_can_be_removed_during_a_build(rocker: &Rocker) {
    let tools = rocker.tools();
    let dockerfile = format!("FROM {tools}\nRUN echo ready; sleep 2\nRUN cat /etc/passwd > /copy");
    let mut build = start_build(rocker, &dockerfile);
    wait_for(&mut build, "ready");
    rocker.rocker(&["rmi", &tools]).ok();
    assert!(build.is_running());
    assert_eq!(build.wait(Duration::from_secs(20)), Some(0));
    assert!(rocker.shell("cat /copy").ok().starts_with("root:"));
}

/// Until they work (M2c), ignoring them would make a wrong image.
pub fn triggers_of_the_base_image_are_refused(rocker: &Rocker) {
    let config = json!({"OnBuild": ["RUN x"]});
    let image = rocker.image("triggers", config, &[tools_layer()]);
    let message = failed(rocker.build(&format!("FROM {image}")));
    assert!(message.contains("Dockerfile:1: "), "{message}");
    assert!(message.contains("ONBUILD"), "{message}");
}

/// REQ-011 waits for a decision. The network of the host is no substitute.
pub fn commands_have_no_network_yet(rocker: &Rocker) {
    let tools = rocker.tools();
    let output = rocker.build(&format!(
        "FROM {tools}\nRUN head -n 9 /proc/net/dev; readlink /proc/self/ns/net"
    ));
    let output = output.ok();
    let host = fs::read_link("/proc/self/ns/net").unwrap();
    assert!(!output.contains(host.to_str().unwrap()), "{output}");
    let interfaces = output.lines().filter(|line| line.contains(": "));
    assert_eq!(interfaces.count(), 1, "{output}");
}
