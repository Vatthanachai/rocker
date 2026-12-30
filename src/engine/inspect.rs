use serde_json::{Map, Value, json};

use super::containers::{find as find_container, recover};
use super::images::find_image;
use crate::error::Error;
use crate::reference::{Reference, Version};
use crate::store::{Container, Image, Store, StoreLock};

/// Everything known about a container or an image. A container is preferred if
/// both match.
///
/// # Errors
///
/// Fails if neither exists or its files cannot be read.
pub fn inspect(store: &Store, input: &str) -> Result<Value, Error> {
    let lock = store.lock()?;
    let containers = recover(&lock, store.privilege())?;
    match find_container(&containers, input) {
        // Read again, because a damaged one is not in the list.
        Ok((id, _)) => return Ok(describe_container(&lock.container(&id)?)),
        Err(Error::ContainerNotFound(_)) => {}
        Err(error) => return Err(error),
    }
    match find_image(&lock, input) {
        Ok((image, _)) => describe_image(&lock, &image),
        Err(Error::ImageNotFound(_)) => Err(Error::NothingFound(input.to_owned())),
        Err(error) => Err(error),
    }
}

fn describe_container(container: &Container) -> Value {
    let (config, state) = (&container.config, &container.state);
    json!({
        "Id": config.id,
        "Name": config.name,
        "Created": config.created_at,
        "Image": config.image_id,
        "State": without_null(json!({
            "Status": state.status,
            "ExitCode": state.exit_code,
            "StartedAt": state.started_at,
            "FinishedAt": state.finished_at,
        })),
        "Config": without_null(json!({
            "Image": config.image,
            "Hostname": config.hostname,
            "User": Some(&config.user).filter(|user| !user.is_empty()),
            // Entrypoint and arguments together.
            "Cmd": config.argv,
            "Env": config.env,
            "WorkingDir": config.working_dir,
            "Tty": config.tty,
            "OpenStdin": config.stdin,
        })),
    })
}

fn describe_image(lock: &StoreLock<'_>, image: &Image) -> Result<Value, Error> {
    let config = lock.image_config(&image.id)?.unwrap_or_default();
    let names = |wanted: fn(&Version) -> bool| -> Vec<String> {
        let names = image.names.iter().filter(|name| wanted(name.version()));
        names.map(Reference::familiar).collect()
    };
    // Cannot fail: all keys are text.
    let defaults = serde_json::to_value(config.config.unwrap_or_default()).unwrap_or_default();
    Ok(without_null(json!({
        "Id": image.id,
        "RepoTags": names(|version| matches!(version, Version::Tag(_))),
        "RepoDigests": names(|version| matches!(version, Version::Digest(_))),
        "Created": config.created,
        "Author": config.author.filter(|author| !author.is_empty()),
        "Architecture": config.other.get("architecture"),
        "Os": config.other.get("os"),
        "Size": image.meta.size,
        "Config": without_empty(defaults),
        "RootFS": {"Type": "layers", "Layers": image.meta.diff_ids},
    })))
}

fn without_null(value: Value) -> Value {
    retain(value, |value| !value.is_null())
}

/// Some tools write empty values for what is not set.
fn without_empty(value: Value) -> Value {
    retain(value, |value| match value {
        Value::Null | Value::Bool(false) => false,
        Value::String(text) => !text.is_empty(),
        Value::Array(items) => !items.is_empty(),
        Value::Object(fields) => !fields.is_empty(),
        _ => true,
    })
}

fn retain(value: Value, keep: impl Fn(&Value) -> bool) -> Value {
    match value {
        Value::Object(fields) => {
            let fields = fields.into_iter().filter(|(_, value)| keep(value));
            fields.collect::<Map<_, _>>().into()
        }
        other => other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unset_values_are_left_out() {
        let value = json!({"a": null, "b": "", "c": [], "d": {}, "e": false, "f": 0, "g": "x"});
        assert_eq!(without_empty(value), json!({"f": 0, "g": "x"}));
    }
}
