use super::DEADLINE;
use futures_lite::{future, StreamExt};
use std::future::Future;
use zbus::{fdo, Message, OwnedObjectPath, Proxy};

async fn manager() -> zbus::Result<Proxy<'static>> {
    Proxy::new(
        &zbus::Connection::session().await?,
        "org.freedesktop.systemd1",
        "/org/freedesktop/systemd1",
        "org.freedesktop.systemd1.Manager",
    )
    .await
}

fn bounded<T>(operation: impl Future<Output = zbus::Result<T>>) -> zbus::Result<T> {
    zbus::block_on(future::or(
        async {
            async_io::Timer::after(DEADLINE).await;
            Err(zbus::Error::Failure(
                "Agent systemd request timed out".into(),
            ))
        },
        operation,
    ))
}

pub(super) fn running() -> bool {
    bounded(async {
        let connection = zbus::Connection::session().await?;
        zbus::fdo::DBusProxy::new(&connection)
            .await?
            .name_has_owner("org.freedesktop.systemd1".try_into()?)
            .await
            .map_err(Into::into)
    })
    .unwrap_or(false)
}

/// The kernel stops every process of the slice where it is.
pub(super) fn freeze(slice: &str) -> zbus::Result<()> {
    bounded(async { manager().await?.call("FreezeUnit", &(slice,)).await })
}

pub(super) fn thaw(slice: &str) -> zbus::Result<()> {
    const GONE: [&str; 2] = [
        "org.freedesktop.systemd1.NoSuchUnit",
        "org.freedesktop.systemd1.UnitInactive",
    ];
    match bounded(async { manager().await?.call("ThawUnit", &(slice,)).await }) {
        // All apps have ended, or this system cannot freeze them.
        Err(zbus::Error::MethodError(name, _, _)) if GONE.contains(&name.as_str()) => Ok(()),
        Err(zbus::Error::FDO(e)) if matches!(*e, fdo::Error::NotSupported(_)) => Ok(()),
        result => result,
    }
}

pub(super) fn stop(slice: &str) -> zbus::Result<()> {
    // The path and the result of a job, if it was one of this slice.
    let ours = |signal: Message| -> zbus::Result<Option<(OwnedObjectPath, String)>> {
        let body = signal.body();
        let (_, path, unit, result): (u32, OwnedObjectPath, &str, String) = body.deserialize()?;
        Ok((unit == slice).then_some((path, result)))
    };
    let gone = || zbus::Error::Failure("Systemd disconnected".into());
    bounded(async {
        let manager = manager().await?;
        // dbus-broker 36 delivers nothing if the match rule names the unit,
        // because the arguments before it are no strings.
        let mut jobs = manager.receive_signal("JobRemoved").await?;
        let mut ended = vec![];
        let calls = async {
            manager.call::<_, _, ()>("Subscribe", &()).await?;
            // Frozen apps cannot act on the request to end. Others answer with an error.
            let _ = manager.call::<_, _, ()>("ThawUnit", &(slice,)).await;
            manager.call("StopUnit", &(slice, "replace")).await
        };
        // A short job can finish before StopUnit returns its object path. And zbus
        // reads no answer while 64 signals wait, which other units can fill.
        let read = async {
            while let Some(signal) = jobs.next().await {
                ended.extend(ours(signal)?);
            }
            Err(gone())
        };
        let job: OwnedObjectPath = match future::or(calls, read).await {
            Ok(job) => job,
            // The manager already collected all the scopes and the slice.
            Err(zbus::Error::MethodError(name, _, _))
                if name.as_str() == "org.freedesktop.systemd1.NoSuchUnit" =>
            {
                return Ok(())
            }
            Err(error) => return Err(error),
        };
        loop {
            if let Some((_, result)) = ended.iter().find(|(path, _)| *path == job) {
                return match result.as_str() {
                    "done" => Ok(()),
                    _ => Err(zbus::Error::Failure(format!("Agent slice stop {result}"))),
                };
            }
            ended.extend(ours(jobs.next().await.ok_or_else(gone)?)?);
        }
    })
}

// ListUnitsByPatterns returns a(ssssssouso). Check the whole unit name locally
// before passing anything to StopUnit.
pub(super) type Unit = (
    String,
    String,
    String,
    String,
    String,
    String,
    OwnedObjectPath,
    u32,
    String,
    OwnedObjectPath,
);

pub(super) fn leftovers() -> zbus::Result<Vec<String>> {
    let pattern = format!("{}*.slice", super::SLICE_PREFIX);
    let units: Vec<Unit> = bounded(async {
        manager()
            .await?
            .call("ListUnitsByPatterns", &(Vec::<&str>::new(), vec![pattern]))
            .await
    })?;
    Ok(units
        .into_iter()
        .map(|unit| unit.0)
        .filter(|name| {
            name.strip_prefix(super::SLICE_PREFIX)
                .and_then(|s| s.strip_suffix(".slice"))
                .is_some_and(|id| {
                    id.len() == 32 && id.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
                })
        })
        .collect())
}
