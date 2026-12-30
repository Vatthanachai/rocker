//! Finds the user a container runs as, from its own `/etc/passwd`.

/// Numeric identity of the main process.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct User {
    pub uid: u32,
    pub gid: u32,
    /// Supplementary groups.
    pub groups: Vec<u32>,
    pub home: String,
}

struct Account<'a> {
    name: &'a str,
    uid: u32,
    gid: u32,
    home: &'a str,
}

/// Resolves `user`, `uid`, `user:group` or `uid:gid`; empty means root. Numbers
/// do not have to exist in the files. The error says what was not found.
pub(super) fn resolve(user: &str, passwd: &str, group: &str) -> Result<User, String> {
    let (user, wanted_group) = match user.split_once(':') {
        Some((user, group)) => (user, (!group.is_empty()).then_some(group)),
        None => (user, None),
    };
    let user = if user.is_empty() { "0" } else { user };

    let accounts = || passwd.lines().filter_map(parse_account);
    let account = accounts().find(|account| account.name == user).or_else(|| {
        let uid = parse_id(user)?;
        accounts().find(|account| account.uid == uid)
    });
    let (uid, gid, home) = match &account {
        Some(account) => (account.uid, account.gid, account.home),
        None => {
            let uid = parse_id(user)
                .ok_or_else(|| format!("user {user:?} is not in /etc/passwd of the image"))?;
            (uid, 0, "")
        }
    };

    let groups = || group.lines().filter_map(parse_group);
    let (gid, groups) = match wanted_group {
        Some(name) => {
            let gid = groups()
                .find(|(candidate, ..)| *candidate == name)
                .map(|(_, gid, _)| gid)
                .or_else(|| parse_id(name))
                .ok_or_else(|| format!("group {name:?} is not in /etc/group of the image"))?;
            (gid, Vec::new())
        }
        None => {
            let name = account.as_ref().map(|account| account.name);
            let member_of = groups()
                .filter(|(_, _, members)| members.split(',').any(|member| Some(member) == name))
                .map(|(_, gid, _)| gid)
                .collect();
            (gid, member_of)
        }
    };
    Ok(User {
        uid,
        gid,
        groups,
        home: if home.is_empty() { "/" } else { home }.to_owned(),
    })
}

/// The largest value means "leave unchanged" to the kernel.
fn parse_id(text: &str) -> Option<u32> {
    text.parse().ok().filter(|id| *id != u32::MAX)
}

fn parse_account(line: &str) -> Option<Account<'_>> {
    let mut fields = line.split(':');
    Some(Account {
        name: fields.next()?,
        uid: parse_id(fields.nth(1)?)?,
        gid: parse_id(fields.next()?)?,
        home: fields.nth(1).unwrap_or_default(),
    })
}

fn parse_group(line: &str) -> Option<(&str, u32, &str)> {
    let mut fields = line.split(':');
    Some((
        fields.next()?,
        parse_id(fields.nth(1)?)?,
        fields.next().unwrap_or_default(),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    const PASSWD: &str = "root:x:0:0:root:/root:/bin/sh\n\
                          broken line\n\
                          app:x:1000:1001:App:/home/app:/bin/sh\n\
                          7:x:70:70::/seven:\n";
    const GROUP: &str = "root:x:0:\nwheel:x:10:root,app\naudio:x:18:app\nstaff:x:50:other\n";

    fn user(uid: u32, gid: u32, groups: &[u32], home: &str) -> User {
        User {
            uid,
            gid,
            groups: groups.to_vec(),
            home: home.to_owned(),
        }
    }

    #[test]
    fn resolves_every_form() {
        for (input, expected) in [
            ("", user(0, 0, &[10], "/root")),
            ("app", user(1000, 1001, &[10, 18], "/home/app")),
            ("1000", user(1000, 1001, &[10, 18], "/home/app")),
            ("app:staff", user(1000, 50, &[], "/home/app")),
            ("app:5", user(1000, 5, &[], "/home/app")),
            ("1000:", user(1000, 1001, &[10, 18], "/home/app")),
            ("4242", user(4242, 0, &[], "/")),
            ("4242:4343", user(4242, 4343, &[], "/")),
            // A name wins over a number.
            ("7", user(70, 70, &[], "/seven")),
        ] {
            assert_eq!(resolve(input, PASSWD, GROUP).unwrap(), expected, "{input}");
        }
    }

    #[test]
    fn works_without_any_files() {
        assert_eq!(resolve("", "", "").unwrap(), user(0, 0, &[], "/"));
        assert_eq!(resolve("5:6", "", "").unwrap(), user(5, 6, &[], "/"));
    }

    #[test]
    fn unknown_names_are_errors() {
        for input in ["nobody", "app:nogroup", "-1", "4294967295", "4294967296"] {
            let error = resolve(input, PASSWD, GROUP).unwrap_err();
            let name = input.rsplit(':').next().unwrap();
            assert!(error.contains(name), "{error}");
        }
    }
}
