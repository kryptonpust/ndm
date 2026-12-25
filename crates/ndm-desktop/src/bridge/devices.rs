//! The person's other devices: `ndm-client` calls behind the Devices page.

use ndm_client::Client;
use ndm_proto::{
    DeviceJobs, DeviceList, DeviceSettings, FetchState, FetchView, JobAction, JoinDevices,
    PairingState, PairingView, Role, StartPairing, UpdateDevice,
};
use tokio::sync::mpsc::UnboundedSender;
use tokio::time::{Duration, sleep};

use super::{Msg, describe};

/// What the page asks for.
#[derive(Debug, Clone)]
pub enum DeviceCmd {
    /// Read the devices, and their downloads too when the page shows them.
    Load {
        /// Also what they download.
        jobs: bool,
    },
    /// Show a code that lets one device in.
    Pair,
    /// Join with another device's code.
    Join(String),
    /// Whether the digits are the same.
    Answer(bool),
    /// Give up the pairing.
    StopPairing,
    /// Change name or role.
    Change {
        /// Device id.
        id: String,
        /// New name.
        name: Option<String>,
        /// New role.
        role: Option<Role>,
    },
    /// Take a device out for good.
    Remove(String),
    /// Take this device out.
    Leave,
    /// Let other devices start downloads here.
    Accept(bool),
    /// Help the others with their downloads.
    Help(bool),
    /// Pause or resume a download over there.
    Control {
        /// Device id.
        device: String,
        /// The job's key there.
        job: String,
        /// Pause (else resume).
        pause: bool,
    },
    /// Copy a finished file here.
    Copy {
        /// Device id.
        device: String,
        /// The job's key there.
        job: String,
        /// Absolute folder.
        folder: String,
    },
}

/// Answers of the daemon about devices.
#[derive(Debug, Clone)]
pub enum DeviceMsg {
    /// The group, this device's side of it, and (if asked for) the downloads.
    Loaded {
        /// The devices.
        list: DeviceList,
        /// This device's settings for the others.
        settings: DeviceSettings,
        /// Downloads of all devices.
        jobs: Option<Vec<DeviceJobs>>,
    },
    /// How the pairing goes; `None`: there is none.
    Pairing(Option<PairingView>),
    /// How a copy goes.
    Copy(FetchView),
}

async fn load(client: &Client, tx: &UnboundedSender<Msg>, jobs: bool) {
    // Asked for every few seconds: a daemon that is away is reported elsewhere.
    let (Ok(list), Ok(settings)) = (client.devices(true).await, client.device_settings().await)
    else {
        return;
    };
    let jobs = match jobs && list.enabled {
        true => client.all_device_jobs().await.ok(),
        false => None,
    };
    let _ = tx.send(Msg::Devices(Box::new(DeviceMsg::Loaded {
        list,
        settings,
        jobs,
    })));
}

async fn change(
    client: &Client,
    f: impl FnOnce(&mut DeviceSettings),
) -> Result<(), ndm_client::ClientError> {
    let mut s = client.device_settings().await?;
    f(&mut s);
    client.set_device_settings(&s).await.map(|_| ())
}

/// Report a pairing until it is over or gone.
async fn follow_pairing(client: &Client, tx: &UnboundedSender<Msg>) {
    while let Ok(p) = client.pairing().await {
        let over = matches!(p.state, PairingState::Done | PairingState::Failed);
        let _ = tx.send(Msg::Devices(Box::new(DeviceMsg::Pairing(Some(p)))));
        if over {
            break;
        }
        sleep(Duration::from_millis(500)).await;
    }
    load(client, tx, true).await;
}

pub(super) async fn run(cmd: DeviceCmd, client: &Client, tx: &UnboundedSender<Msg>) {
    let fail = |e: ndm_client::ClientError| {
        let _ = tx.send(Msg::Error(describe(&e)));
    };
    let done = match cmd {
        DeviceCmd::Load { jobs } => return load(client, tx, jobs).await,
        DeviceCmd::Pair => match client.start_pairing(&StartPairing::default()).await {
            Ok(_) => return follow_pairing(client, tx).await,
            Err(e) => Err(e),
        },
        DeviceCmd::Join(code) => {
            let how = JoinDevices { code, name: None };
            match client.join_devices(&how).await {
                Ok(_) => return follow_pairing(client, tx).await,
                Err(e) => Err(e),
            }
        }
        DeviceCmd::Answer(yes) => client.answer_pairing(yes).await,
        DeviceCmd::StopPairing => client.stop_pairing().await,
        DeviceCmd::Change { id, name, role } => client
            .update_device(&id, &UpdateDevice { name, role })
            .await
            .map(|_| ()),
        DeviceCmd::Remove(id) => client.remove_device(&id).await,
        DeviceCmd::Leave => client.leave_devices().await,
        DeviceCmd::Accept(on) => change(client, |s| s.accept_jobs = on).await,
        DeviceCmd::Help(on) => change(client, |s| s.help = on).await,
        DeviceCmd::Control { device, job, pause } => {
            let Ok(id) = job.parse() else { return };
            let action = if pause {
                JobAction::Pause
            } else {
                JobAction::Resume
            };
            client.control_on(&device, id, action).await.map(|_| ())
        }
        DeviceCmd::Copy {
            device,
            job,
            folder,
        } => {
            let Ok(id) = job.parse() else { return };
            match client.fetch_from(&device, id, &folder).await {
                Ok(mut f) => loop {
                    let over = matches!(
                        f.state,
                        FetchState::Done | FetchState::Failed | FetchState::Stopped
                    );
                    let key = f.id.clone();
                    let _ = tx.send(Msg::Devices(Box::new(DeviceMsg::Copy(f))));
                    if over {
                        return;
                    }
                    sleep(Duration::from_millis(400)).await;
                    match client.fetch_state(&key).await {
                        Ok(next) => f = next,
                        Err(e) => break Err(e),
                    }
                },
                Err(e) => Err(e),
            }
        }
    };
    if let Err(e) = done {
        fail(e);
    }
    load(client, tx, true).await;
}
