//! The person's other devices (NDM Mesh, `docs/mesh.md`). `device` is a device id: resolve
//! what a person typed with [`Client::find_device`] first.

use ndm_proto::{
    AnswerPairing, DeviceJobs, DeviceList, DeviceLogEntry, DeviceSettings, DeviceView, FetchFile,
    FetchView, JobAction, JobList, JobView, JoinDevices, PairingView, StartPairing, SubmitRequest,
    SubmitResponse, UpdateDevice,
};
use ndm_types::{JobId, JobRequest};

use crate::{Client, ClientError, EventStream, http};

impl Client {
    /// All devices, this one first. `probe`: ask each how it is, which takes some seconds
    /// when one is off.
    pub async fn devices(&self, probe: bool) -> Result<DeviceList, ClientError> {
        http::call(self, "GET", &format!("/devices?probe={probe}"), None::<&()>).await
    }

    /// A device by name (upper and lower case are the same), id or the start of its id.
    pub async fn find_device(&self, name: &str) -> Result<DeviceView, ClientError> {
        let all = self.devices(false).await?.devices;
        if all.is_empty() {
            return Err(ClientError::Other(
                "no other device is paired yet; `ndm devices pair` starts it".into(),
            ));
        }
        let want = name.trim().to_lowercase();
        let mut hits: Vec<_> = all
            .iter()
            .filter(|d| d.name.to_lowercase() == want)
            .collect();
        if hits.is_empty() && want.len() >= 4 {
            hits = all
                .iter()
                .filter(|d| d.id.starts_with(&want) || d.id[3..].starts_with(&want))
                .collect();
        }
        match hits.as_slice() {
            [one] => Ok((*one).clone()),
            [] => {
                let names: Vec<_> = all.iter().map(|d| d.name.as_str()).collect();
                Err(ClientError::Other(format!(
                    "there is no device {name:?}; there are: {}",
                    names.join(", ")
                )))
            }
            _ => Err(ClientError::Other(format!(
                "several devices are called {name:?}; use the id"
            ))),
        }
    }

    /// Let one new device in; the answer has the code for it.
    pub async fn start_pairing(&self, how: &StartPairing) -> Result<PairingView, ClientError> {
        http::call(self, "POST", "/devices/pair", Some(how)).await
    }

    /// The pairing going on, on either side.
    pub async fn pairing(&self) -> Result<PairingView, ClientError> {
        http::call(self, "GET", "/devices/pair", None::<&()>).await
    }

    /// Whether both devices show the same digits.
    pub async fn answer_pairing(&self, approve: bool) -> Result<(), ClientError> {
        let body = AnswerPairing { approve };
        http::send_only(self, "POST", "/devices/pair/answer", &body).await
    }

    /// Give up the pairing going on.
    pub async fn stop_pairing(&self) -> Result<(), ClientError> {
        http::call_empty(self, "DELETE", "/devices/pair").await
    }

    /// Join the group of the device that shows a code.
    pub async fn join_devices(&self, how: &JoinDevices) -> Result<PairingView, ClientError> {
        http::call(self, "POST", "/devices/join", Some(how)).await
    }

    /// Leave the group and forget it.
    pub async fn leave_devices(&self) -> Result<(), ClientError> {
        http::call_empty(self, "POST", "/devices/leave").await
    }

    /// Change a device's name or role.
    pub async fn update_device(
        &self,
        device: &str,
        change: &UpdateDevice,
    ) -> Result<DeviceList, ClientError> {
        http::call(self, "PUT", &format!("/devices/{device}"), Some(change)).await
    }

    /// Take a device out of the group, for good.
    pub async fn remove_device(&self, device: &str) -> Result<(), ClientError> {
        http::call_empty(self, "DELETE", &format!("/devices/{device}")).await
    }

    /// What this device allows the others.
    pub async fn device_settings(&self) -> Result<DeviceSettings, ClientError> {
        http::call(self, "GET", "/devices/settings", None::<&()>).await
    }

    /// Replace what this device allows the others.
    pub async fn set_device_settings(
        &self,
        settings: &DeviceSettings,
    ) -> Result<DeviceSettings, ClientError> {
        http::call(self, "PUT", "/devices/settings", Some(settings)).await
    }

    /// What other devices did, or tried to do, here; newest first.
    pub async fn device_log(&self, limit: u32) -> Result<Vec<DeviceLogEntry>, ClientError> {
        let at = format!("/devices/log?limit={limit}");
        http::call(self, "GET", &at, None::<&()>).await
    }

    /// The downloads of all devices.
    pub async fn all_device_jobs(&self) -> Result<Vec<DeviceJobs>, ClientError> {
        http::call(self, "GET", "/devices/jobs", None::<&()>).await
    }

    /// The downloads of one other device.
    pub async fn device_jobs(&self, device: &str) -> Result<JobList, ClientError> {
        http::call(self, "GET", &format!("/devices/{device}/jobs"), None::<&()>).await
    }

    /// One download of another device.
    pub async fn device_job(&self, device: &str, id: JobId) -> Result<JobView, ClientError> {
        let at = format!("/devices/{device}/jobs/{id}");
        http::call(self, "GET", &at, None::<&()>).await
    }

    /// Start a download on another device. `request`'s destination is a relative folder: a
    /// subfolder of the one that device keeps for this.
    pub async fn submit_to(
        &self,
        device: &str,
        request: &JobRequest,
        force: bool,
    ) -> Result<SubmitResponse, ClientError> {
        let body = SubmitRequest {
            request: request.clone(),
            force,
            automation: None,
        };
        http::call(
            self,
            "POST",
            &format!("/devices/{device}/jobs"),
            Some(&body),
        )
        .await
    }

    /// Pause, continue or cancel a download on another device.
    pub async fn control_on(
        &self,
        device: &str,
        id: JobId,
        action: JobAction,
    ) -> Result<JobView, ClientError> {
        let at = format!("/devices/{device}/jobs/{id}/{}", action.as_str());
        http::call(self, "POST", &at, None::<&()>).await
    }

    /// Copy a finished file from another device into `directory` (absolute). Returns at
    /// once; follow with [`Client::fetch_state`].
    pub async fn fetch_from(
        &self,
        device: &str,
        id: JobId,
        directory: &str,
    ) -> Result<FetchView, ClientError> {
        let body = FetchFile {
            directory: directory.to_owned(),
        };
        let at = format!("/devices/{device}/jobs/{id}/fetch");
        http::call(self, "POST", &at, Some(&body)).await
    }

    /// How a copy is doing.
    pub async fn fetch_state(&self, fetch: &str) -> Result<FetchView, ClientError> {
        let at = format!("/devices/fetches/{fetch}");
        http::call(self, "GET", &at, None::<&()>).await
    }

    /// Stop a copy; what is there is kept for the next time.
    pub async fn stop_fetch(&self, fetch: &str) -> Result<(), ClientError> {
        http::call_empty(self, "DELETE", &format!("/devices/fetches/{fetch}")).await
    }

    /// Like [`Client::events`], for the downloads of another device (take `from` from
    /// [`Client::device_jobs`]).
    pub fn device_events(&self, device: &str, from: Option<(String, u64)>) -> EventStream {
        EventStream::at(self.clone(), format!("/devices/{device}/events"), from)
    }

    /// Resolve the id, or unique id prefix, of a download on another device.
    pub async fn find_device_job(
        &self,
        device: &str,
        id_or_prefix: &str,
    ) -> Result<JobView, ClientError> {
        if let Ok(id) = id_or_prefix.parse::<JobId>() {
            return self.device_job(device, id).await;
        }
        crate::by_prefix(self.device_jobs(device).await?.jobs, id_or_prefix)
    }
}
