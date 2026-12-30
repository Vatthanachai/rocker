//! What builds do with real root. How to run it is described in `readme.md`.

mod common;

use std::fs::{self, File};
use std::os::fd::AsFd;
use std::os::unix::fs::MetadataExt;

use common::container::{Rocker, tools_layer};
use common::layer::Layer;
use common::list;
use rocker::Privilege;
use rocker::store::{pack, unpack};
use serde_json::json;

// Everything that also works in a user namespace, again with real root.
common::builds::test_builds!(Privilege::Root, [ignore = "requires root"]);

/// AC-007-1 and AC-007-9
#[test]
#[ignore = "requires root"]
fn files_have_the_right_owner() {
    let rocker = Rocker::new(Privilege::Root);
    let tools = rocker.tools();
    let dockerfile = format!(
        "FROM {tools}\nUSER app\nCOPY f /plain\nCOPY --chown=app d /named\n\
         COPY --chown=12:extra f /made/dir/f\nCOPY --chown=77 --chmod=4755 f link /numbers/\n\
         COPY --chown=77 d /named\nWORKDIR /work/dir\nRUN echo x > made"
    );
    let files = [
        ("Dockerfile", dockerfile.as_str()),
        ("f", ""),
        ("d/sub/f", ""),
    ];
    let context = rocker.context(&files);
    std::os::unix::fs::symlink("f", context.join("d/link")).unwrap();
    std::os::unix::fs::symlink("f", context.join("link")).unwrap();
    rocker.build_context(&context, &[]).ok();
    let script = "stat -c '%n %u:%g %a' /plain /named /named/sub /made /made/dir/f \
                  /numbers/f /work /work/dir /work/dir/made; stat -c '%n %u:%g' /named/link";
    let output = rocker.shell(script).ok();
    for line in [
        "/plain 0:0 644",
        // Created by the first of the two, whose content the second replaced.
        "/named 1000:1001 755",
        "/named/sub 1000:1001 755",
        "/named/link 77:77",
        "/made 12:1500 755",
        "/made/dir/f 12:1500 644",
        "/numbers/f 77:77 4755",
        "/work 1000:1001 755",
        "/work/dir 1000:1001 755",
        "/work/dir/made 1000:1001 644",
    ] {
        assert!(output.lines().any(|l| l == line), "{line}: {output}");
    }
}

/// AC-018-2 and AC-018-3: commands of a build have no more rights than others.
#[test]
#[ignore = "requires root"]
fn commands_of_a_build_are_restricted() {
    let rocker = Rocker::new(Privilege::Root);
    let tools = rocker.tools();
    let show = "while read name value; do [ $name != CapEff: ] || echo caps $value; done \
                < /proc/self/status; mknod /disk b 8 0 || echo refused";
    let built = rocker.build(&format!("FROM {tools}\nRUN {show}")).ok();
    let run = rocker
        .rocker(&["run", "--rm", &tools, "sh", "-c", show])
        .ok();
    assert!(
        run.starts_with("caps ") && run.ends_with("refused\n"),
        "{run}"
    );
    assert!(built.contains(&run), "{built} {run}");
}

/// Root gets the groups that list it, as with Docker.
#[test]
#[ignore = "requires root"]
fn supplementary_groups_come_from_the_image() {
    let rocker = Rocker::new(Privilege::Root);
    let groups = "root:x:0:root\nbin:x:1:root,bin,daemon\nwheel:x:10:root,app\nvideo:x:27:root\n\
                  other:x:50:x\nown:x:1001:\n";
    let layer = Layer::new().file("etc/group", groups).finish();
    let config = json!({"Env": ["PATH=/bin"]});
    let image = rocker.image("groups", config, &[tools_layer(), layer]);
    let show = "while read name value; do [ $name != Groups: ] || echo $value; done \
                < /proc/self/status";
    let dockerfile = format!(
        "FROM {image}\nRUN {show}\nUSER app\nRUN {show}\nUSER app:other\nRUN {show}\n\
         USER 5:6\nRUN {show}"
    );
    let output = rocker.build(&dockerfile).ok();
    let shown: Vec<&str> = output.lines().filter(|l| !l.starts_with('[')).collect();
    let expected = ["0 1 10 27", "10 1001", "50", "6"];
    assert_eq!(shown[..4], expected, "{output}");
    for (user, expected) in [None, Some("app"), Some("app:other"), Some("5:6")]
        .into_iter()
        .zip(expected)
    {
        let mut args = vec!["run", "--rm"];
        args.extend(user.iter().flat_map(|user| ["-u", user]));
        args.extend([image.as_str(), "sh", "-c", show]);
        assert_eq!(rocker.rocker(&args).ok(), format!("{expected}\n"));
    }
}

/// The digest of a layer has to stand for all of its content.
#[test]
#[ignore = "requires root"]
fn stored_layers_match_their_digest() {
    let rocker = Rocker::new(Privilege::Root);
    let null = Layer::new()
        .device(tar::EntryType::Char, "null", 1, 3)
        .device(tar::EntryType::Block, "disk", 8, 1)
        .finish();
    let config = json!({"Env": ["PATH=/bin"]});
    let image = rocker.image("devices", config, &[tools_layer(), null]);
    let dockerfile = format!(
        "FROM {image}\nCOPY --chown=300000:1 f /f\nRUN rm /null /etc/group && chmod 600 /disk && \
         rm -r /bin/id && mkdir /etc/new"
    );
    rocker.build_with(&dockerfile, &[("f", "x")], &[]).ok();
    let layers = rocker.inspect("app:1")["RootFS"]["Layers"].take();
    let layers = layers.as_array().unwrap();
    assert_eq!(layers.len(), 4);
    for layer in &layers[2..] {
        let hex = layer.as_str().unwrap().trim_start_matches("sha256:");
        let stored = rocker.root().join("layers").join(hex).join("diff");
        let mut archive = Vec::new();
        pack(&stored, &mut archive, Privilege::Root).unwrap();
        let digest = rocker::digest::Digest::of(&archive).to_string();
        assert_eq!(digest, layer.as_str().unwrap());

        // Another machine would get the same files.
        let base = tempfile::tempdir().unwrap();
        let directory = File::open(base.path()).unwrap();
        unpack(&archive[..], directory.as_fd(), Privilege::Root).unwrap();
        assert_eq!(list(base.path()), list(&stored));
        for name in list(&stored) {
            let meta = |path: &std::path::Path| {
                let meta = fs::symlink_metadata(path.join(&name)).unwrap();
                (meta.mode(), meta.uid(), meta.gid(), meta.rdev())
            };
            assert_eq!(meta(base.path()), meta(&stored), "{name}");
        }
    }
}
