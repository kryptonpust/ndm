//! Client calls for automation: windows, default conditions, watch folders,
//! a job's schedule, "start now".

use ndm_proto::{AutomationView, JobView, SubmitRequest, SubmitResponse};
use ndm_types::automation::{
    ConditionDefaults, JobAutomation, NewWatchFolder, NewWindow, WatchFolder, WindowDef,
};
use ndm_types::{JobId, JobRequest};

use crate::{Client, ClientError, http};

impl Client {
    /// Submit a download with a schedule and conditions (`None`: the default conditions).
    pub async fn submit_with(
        &self,
        request: &JobRequest,
        force: bool,
        automation: Option<JobAutomation>,
    ) -> Result<SubmitResponse, ClientError> {
        let body = SubmitRequest {
            request: request.clone(),
            force,
            automation,
        };
        http::call(self, "POST", "/jobs", Some(&body)).await
    }

    /// Download windows, default conditions, watch folders and the daemon's live state.
    pub async fn automation(&self) -> Result<AutomationView, ClientError> {
        http::call(self, "GET", "/automation", None::<&()>).await
    }

    /// Replace the conditions new downloads get by default.
    pub async fn set_condition_defaults(
        &self,
        defaults: ConditionDefaults,
    ) -> Result<ConditionDefaults, ClientError> {
        http::call(self, "PUT", "/automation/defaults", Some(&defaults)).await
    }

    /// Add a download window.
    pub async fn add_window(&self, window: NewWindow) -> Result<WindowDef, ClientError> {
        http::call(self, "POST", "/automation/windows", Some(&window)).await
    }

    /// Remove a download window.
    pub async fn remove_window(&self, id: i64) -> Result<(), ClientError> {
        http::call_empty(self, "DELETE", &format!("/automation/windows/{id}")).await
    }

    /// Watch a folder.
    pub async fn add_watch_folder(
        &self,
        folder: NewWatchFolder,
    ) -> Result<WatchFolder, ClientError> {
        http::call(self, "POST", "/automation/watch", Some(&folder)).await
    }

    /// Stop watching a folder.
    pub async fn remove_watch_folder(&self, id: i64) -> Result<(), ClientError> {
        http::call_empty(self, "DELETE", &format!("/automation/watch/{id}")).await
    }

    /// Replace a job's schedule and conditions (an empty value removes them).
    pub async fn set_job_automation(
        &self,
        id: JobId,
        automation: JobAutomation,
    ) -> Result<JobView, ClientError> {
        http::call(
            self,
            "PUT",
            &format!("/jobs/{id}/automation"),
            Some(&automation),
        )
        .await
    }

    /// Run a job now, whatever its schedule and conditions say.
    pub async fn start_now(&self, id: JobId) -> Result<JobView, ClientError> {
        http::call(self, "POST", &format!("/jobs/{id}/start-now"), None::<&()>).await
    }
}
