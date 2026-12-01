//! GNOME (Mutter): a virtual monitor of the client's size through
//! `org.gnome.Mutter.ScreenCast` `RecordVirtual`, as GNOME Remote Desktop does.
//! No dialog. Mutter sizes the monitor from the format the consumer negotiates
//! (see [`crate::pipewire::set_preferred`]); it disappears with the session.

use std::collections::HashMap;
use std::time::Duration;

use anyhow::{Context, Result};
use ashpd::zbus::{OwnedObjectPath, Variant};
use ashpd::zbus;
use futures_util::StreamExt;
use tracing::{info, warn};

const DEST: &str = "org.gnome.Mutter.ScreenCast";
const PATH: &str = "/org/gnome/Mutter/ScreenCast";
const SESSION: &str = "org.gnome.Mutter.ScreenCast.Session";
const STREAM: &str = "org.gnome.Mutter.ScreenCast.Stream";
const CURSOR_EMBEDDED: u32 = 1;

fn block<T>(f: impl std::future::Future<Output = Result<T>>) -> Result<T> {
    match tokio::runtime::Handle::try_current() {
        Ok(h) => tokio::task::block_in_place(|| h.block_on(f)),
        Err(_) => tokio::runtime::Builder::new_current_thread().enable_all().build()?.block_on(f),
    }
}

/// A running Mutter virtual monitor; dropping it removes the monitor.
pub struct VirtualMonitor {
    pub node: u32,
    conn: zbus::Connection,
    session: OwnedObjectPath,
}

impl VirtualMonitor {
    /// Create the monitor and start its stream. Its size is set when the PipeWire
    /// consumer connects to `node`.
    pub fn start() -> Result<Self> {
        block(async {
            let conn = zbus::Connection::session().await?;
            let props: HashMap<&str, Variant> = HashMap::new();
            let reply = conn
                .call_method(Some(DEST), PATH, Some(DEST), "CreateSession", &(props,))
                .await
                .context("GNOME screen cast (org.gnome.Mutter.ScreenCast) unavailable")?;
            let session: OwnedObjectPath = reply.body().deserialize()?;
            let mut props: HashMap<&str, Variant> = HashMap::new();
            props.insert("cursor-mode", Variant::U32(CURSOR_EMBEDDED));
            // A monitor like the others (Mutter 44+), not a remote-desktop-only one.
            props.insert("is-platform", Variant::Bool(true));
            let reply = conn
                .call_method(Some(DEST), session.as_str(), Some(SESSION), "RecordVirtual", &(props,))
                .await
                .context("Mutter refused to create a virtual monitor (GNOME 40 or later is needed)")?;
            let stream: OwnedObjectPath = reply.body().deserialize()?;
            let proxy = zbus::Proxy::new(&conn, DEST, stream.as_str(), STREAM).await?;
            let mut added = proxy.receive_signal("PipeWireStreamAdded").await?;
            conn.call_method(Some(DEST), session.as_str(), Some(SESSION), "Start", &()).await.context("starting the virtual monitor")?;
            let msg = tokio::time::timeout(Duration::from_secs(5), added.next()).await.ok().flatten().context("Mutter did not create the PipeWire stream")?;
            let node: u32 = msg.body().deserialize()?;
            info!("GNOME virtual monitor -> PipeWire node {node}");
            Ok(Self { node, conn, session })
        })
    }
}

impl Drop for VirtualMonitor {
    fn drop(&mut self) {
        let (conn, session) = (self.conn.clone(), self.session.clone());
        let r = block(async move {
            conn.call_method(Some(DEST), session.as_str(), Some(SESSION), "Stop", &()).await?;
            Ok(())
        });
        if let Err(e) = r {
            warn!("stopping the GNOME virtual monitor: {e:#}");
        }
    }
}
