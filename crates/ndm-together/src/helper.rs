//! Another device asks for help with a download.

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
pub use ndm_mesh::is_own;
use ndm_mesh::{Channel, ChannelHandler, ChannelReceiver, ChannelSender, DeviceId};
use ndm_proto::DeviceSettings;
use ndm_swarm::{Options, Place, Policy, Power, SignedManifest, Swarm};
use tokio::sync::{mpsc, watch};
use url::Url;

use crate::adapter::{Me, Seed, may_share};
use crate::lines::Here;
use crate::session::Session;
use crate::wire::{self, Answer, No, Say};
use crate::{Inner, lock};

/// How long the asking device may take to say "go".
const GO: Duration = Duration::from_secs(60);
/// How long to wait for a device that asked and then vanished.
const ORPHAN: Duration = Duration::from_secs(30);
/// How often to look at the power supply, the network and the settings.
const LOOK: Duration = Duration::from_secs(2);
/// Free space wanted beyond what is held at most.
const SPARE_DISK: u64 = 1 << 30;

/// Takes the questions.
pub struct Asked(pub Arc<Inner>);

#[async_trait]
impl ChannelHandler for Asked {
    async fn accept(&self, ch: Channel) {
        let peer = ch.peer();
        let task = help(Arc::clone(&self.0), ch);
        if let Err(e) = self.0.tasks.track_future(task).await {
            tracing::debug!(device = %peer, error = e, "a request for help came to nothing");
        }
    }
}

/// What this device would say no to now.
pub(crate) fn refusal(s: &DeviceSettings, now: Power) -> Option<No> {
    let held = s.held_back(now.metered, now.low_battery);
    if !s.help {
        Some(No::Off)
    } else if held.metered {
        Some(No::Metered)
    } else if held.low_battery {
        Some(No::Battery)
    } else {
        None
    }
}

/// What the person sees in the log: the address without what may be secret in it.
fn shown(url: &Url) -> String {
    format!("{}{}", url.host_str().unwrap_or_default(), url.path())
}

async fn no(tx: &mut ChannelSender, why: No) -> Result<(), String> {
    wire::send(tx, &Answer::No { why }).await
}

async fn help(this: Arc<Inner>, ch: Channel) -> Result<(), String> {
    let peer = ch.peer();
    let (ask, mut tx, rx) = wire::first::<wire::Ask>(ch).await?;
    let me = this.mesh.this_device().ok_or("no keys")?;
    let identity = Arc::new(Me {
        mesh: this.mesh.clone(),
        id: me,
    });
    let m = ask.manifest().ok_or("no manifest")?;
    let m = SignedManifest::decode(m, identity.as_ref()).map_err(|e| e.to_string())?;
    let (wants, by) = (m.manifest().targets(), m.manifest().originator());
    let url = m.manifest().source().url().clone();
    // It asks for itself, not in the name of another one.
    if by.0 != *peer.as_bytes() || *wants != [by] {
        this.mesh
            .note(peer, "help", false, "the request was not its own");
        return no(&mut tx, No::NotThis).await;
    }
    let settings = this.mesh.settings();
    let mut why = refusal(&settings, (this.power)());
    // Larger pieces would hold more than `max_held` of them were meant to.
    let piece = m.manifest().grid().piece_size();
    if why.is_none()
        && (!this.cfg.allow_loopback && is_own(&url)
            || piece > ndm_swarm::DEFAULT_PIECE_SIZE
            || !may_share(&this.mesh, peer))
    {
        why = Some(No::NotThis);
    }
    let held = this.cfg.max_held as u64 * piece;
    let room = std::fs::create_dir_all(&this.cfg.temp)
        .and_then(|()| fs4::available_space(&this.cfg.temp))
        .is_ok_and(|free| free > held + SPARE_DISK);
    let slot = Arc::clone(&this.helping).try_acquire_owned();
    if why.is_none() && (slot.is_err() || !room || this.stop.is_cancelled()) {
        why = Some(No::Busy);
    }
    if let Some(why) = why {
        let detail = format!("{}: {why:?}", shown(&url));
        this.mesh.note(peer, "help", false, &detail);
        return no(&mut tx, why).await;
    }
    let here = Here::look(settings.line.clone(), m.id()).await;
    wire::send(&mut tx, &Answer::Yes { line: here.facts }).await?;

    // `recv` must not be broken off, so a task of its own reads.
    let (says_tx, mut says) = mpsc::channel(4);
    tokio::spawn(read(rx, says_tx));
    let devices = match tokio::time::timeout(GO, says.recv()).await {
        Ok(Some(Say::Go { devices })) => parse(&devices)?,
        _ => return Ok(()), // not needed after all
    };

    this.mesh.note(peer, "help", true, &shown(&url));
    let stop = this.stop.child_token();
    let _guard = stop.clone().drop_guard();
    let (session, links) = Session::new(m.id(), me, stop.clone());
    session.set_peers(&this.mesh, &devices);
    // Asked again for the same download (the other device was restarted): start afresh.
    if let Some(old) = lock(&this.sessions).insert(m.id(), Arc::clone(&session)) {
        old.stop.cancel();
    }
    let result = {
        let (power_tx, power) = watch::channel((this.power)());
        let seed = this.engine.seed_for(&url).map_err(|e| e.to_string())?;
        let mut options = Options {
            orphan_timeout: ORPHAN,
            ..Options::default()
        };
        options.sched.web_slots = this.cfg.help_connections;
        options.sched.max_held = this.cfg.max_held;
        let run = ndm_swarm::run(Swarm {
            manifest: m.clone(),
            identity,
            place: Place::Temp(this.cfg.temp.clone()),
            seed: Arc::new(Seed(seed)),
            links,
            leave_out: mpsc::channel(1).1,
            lane: None,
            capacity: 0,
            policy: Policy {
                never_use: false,
                on_metered: settings.help_on_metered,
                on_low_battery: settings.help_on_battery,
                ..Policy::default()
            },
            power,
            progress: None,
            cancel: stop.clone(),
            options,
        });
        let watch = watch_over(&this, peer, &session, &mut says, &power_tx);
        tokio::pin!(run, watch);
        tokio::select! {
            r = &mut run => r,
            () = &mut watch => {
                stop.cancel();
                run.await
            }
        }
    };
    {
        let mut all = lock(&this.sessions);
        if all.get(&m.id()).is_some_and(|s| Arc::ptr_eq(s, &session)) {
            all.remove(&m.id());
        }
    }
    drop(slot);
    if let Err(e) = result {
        tracing::debug!(device = %peer, error = %e, "helping ended");
    }
    Ok(())
}

fn parse(devices: &[String]) -> Result<Vec<DeviceId>, String> {
    if devices.len() > ndm_swarm::message::MAX_LINKED {
        return Err("too many devices".into());
    }
    let one = |d: &String| {
        let mut b = [0; 16];
        hex::decode_to_slice(d, &mut b).map_err(|_| "a device id is wrong".to_owned())?;
        Ok(DeviceId::from_bytes(b))
    };
    devices.iter().map(one).collect()
}

async fn read(mut rx: ChannelReceiver, to: mpsc::Sender<Say>) {
    while let Ok(Some(say)) = wire::recv::<Say>(&mut rx).await {
        if to.send(say).await.is_err() {
            return;
        }
    }
}

/// Returns when helping must end at once.
async fn watch_over(
    this: &Inner,
    peer: DeviceId,
    session: &Arc<Session>,
    says: &mut mpsc::Receiver<Say>,
    power: &watch::Sender<Power>,
) {
    let mut group = this.mesh.subscribe();
    let mut look = tokio::time::interval(LOOK);
    let mut listening = true;
    loop {
        tokio::select! {
            say = says.recv(), if listening => match say {
                Some(Say::Go { devices }) => match parse(&devices) {
                    Ok(d) => session.set_peers(&this.mesh, &d),
                    Err(_) => return,
                },
                Some(Say::Stop) => return,
                // Lost, not dismissed. The swarm waits a while for it.
                None => listening = false,
            },
            r = group.changed() => if r.is_err() {
                return;
            },
            _ = look.tick() => {
                let now = (this.power)();
                power.send_if_modified(|p| std::mem::replace(p, now) != now);
                if !this.mesh.settings().help {
                    return;
                }
            }
        }
        // A device taken out of the group, or let only receive, drops out at once,
        // whichever of the two it is.
        if !may_share(&this.mesh, peer) {
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn own_addresses() {
        let own = |s: &str| is_own(&s.parse().expect("url"));
        for u in [
            "http://localhost/f",
            "http://LOCALHOST.:80/f",
            "http://a.localhost/f",
            "http://127.0.0.1/f",
            "http://127.9.9.9/f",
            "http://0.0.0.0/f",
            "http://[::1]/f",
            "http://[::ffff:127.0.0.1]/f",
            "http://2130706433/f",
            "http://ip6-localhost/f",
            "http://localhost.localdomain/f",
        ] {
            assert!(own(u), "{u}");
        }
        for u in [
            "http://192.168.1.5/f",
            "https://example.org/f",
            "http://[2001:db8::1]/",
        ] {
            assert!(!own(u), "{u}");
        }
    }

    #[test]
    fn what_the_person_allows() {
        let mut s = DeviceSettings::default();
        let now = |metered, low_battery| Power {
            metered,
            low_battery,
        };
        assert_eq!(refusal(&s, now(false, false)), None);
        assert_eq!(refusal(&s, now(true, false)), Some(No::Metered));
        assert_eq!(refusal(&s, now(false, true)), Some(No::Battery));
        (s.help_on_metered, s.help_on_battery) = (true, true);
        assert_eq!(refusal(&s, now(true, true)), None);
        s.help = false;
        assert_eq!(refusal(&s, now(false, false)), Some(No::Off));
    }
}
