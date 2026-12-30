//! Builds that install packages from the internet. Works without root, but only
//! root can check the owners of files.

mod common;

use common::container::Rocker;
use rocker::Privilege;

/// The reference files of `docs/requirements/rocker-v1.md`.
const REFERENCE: &str = r#"ARG ALPINE_VERSION=3.22
FROM alpine:${ALPINE_VERSION}
ARG APP_VERSION=dev
ENV APP_VERSION=${APP_VERSION}
LABEL org.opencontainers.image.title="rocker-hello"
WORKDIR /srv/www
RUN apk add --no-cache busybox-extras \
 && adduser -D -u 10001 app
COPY --chown=app:app public/ ./
RUN echo "version=${APP_VERSION}" > version.txt
USER app
EXPOSE 8080
ENTRYPOINT ["httpd"]
CMD ["-f", "-p", "8080", "-h", "/srv/www"]
"#;

fn rocker() -> Rocker {
    Rocker::new(if rustix::process::geteuid().is_root() {
        Privilege::Root
    } else {
        Privilege::Unprivileged
    })
}

/// AC-006-1, AC-007-1 and AC-007-2
#[test]
#[ignore = "needs the internet"]
fn the_reference_files_become_an_image() {
    let rocker = rocker();
    let files = [
        (".dockerignore", "public/*.secret\n"),
        ("public/index.html", "hello rocker\n"),
        ("public/token.secret", "secret\n"),
    ];
    rocker.build_with(REFERENCE, &files, &[]).ok();
    let (user, owner) = match rocker.mode {
        Privilege::Root => ("app", "10001"),
        // Knows no other users than root.
        Privilege::Unprivileged => ("root", "0"),
    };
    let check = format!(
        "FROM app:1\nUSER {user}\nRUN id -u; pwd; cat version.txt; stat -c '%n %u' *\n\
         RUN httpd -p 8080 -h /srv/www && wget -qO- http://localhost:8080/"
    );
    let output = rocker.build(&check).ok();
    let expected = format!("{owner}\n/srv/www\nversion=dev\nindex.html {owner}\nversion.txt 0\n");
    assert!(output.contains(&expected), "{output}");
    assert!(output.contains("\nhello rocker\n"), "{output}");

    let options = ["--build-arg", "APP_VERSION=2.0"];
    rocker.build_with(REFERENCE, &files, &options).ok();
    let output = rocker
        .build(&format!("FROM app:1\nUSER {user}\nRUN cat version.txt"))
        .ok();
    assert!(output.contains("\nversion=2.0\n"), "{output}");
}

/// AC-011-1 and AC-011-2
#[test]
#[ignore = "needs the internet"]
fn packages_can_be_installed_and_used() {
    let rocker = rocker();
    let dockerfile = "FROM alpine:3.22\nRUN apk add --no-cache curl\n\
                      CMD curl -sS -o /dev/null -w '%{http_code}' https://www.google.com/";
    rocker.build(dockerfile).ok();
    let ran = rocker.rocker(&["run", "--rm", "app:1"]);
    assert_eq!(ran.stderr, "");
    assert_eq!(ran.ok(), "200");
}
