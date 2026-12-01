use crate::get_build_arch;
use backoff::ExponentialBackoff;
use janitor_types::api::runner::FinishResponse;
use janitor_types::api::worker::{Assignment, Metadata};
use janitor_types::{Campaign, CodebaseName, RunId};
use reqwest::multipart::{Form, Part};
use reqwest::{Error as ReqwestError, Response, StatusCode, Url};
use serde::{Deserialize, Serialize};
use std::error::Error;
use std::path::Path;

#[derive(Debug)]
pub enum AssignmentError {
    Failure(String),
    EmptyQueue,
}

impl std::fmt::Display for AssignmentError {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        match self {
            AssignmentError::Failure(msg) => write!(f, "AssignmentError: {}", msg),
            AssignmentError::EmptyQueue => write!(f, "AssignmentError: EmptyQueue"),
        }
    }
}

impl std::error::Error for AssignmentError {}

/// How the runner can reach the worker while the run is in progress.
#[derive(Debug, Serialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
enum Backchannel<'a> {
    Http { url: &'a Url },
    Jenkins { url: &'a Url },
}

/// Body of a request to the runner for a new assignment.
#[derive(Debug, Serialize)]
struct AssignmentRequest<'a> {
    node: &'a str,
    archs: Vec<String>,
    worker_link: Option<&'a Url>,
    backchannel: Option<Backchannel<'a>>,
    codebase: Option<&'a CodebaseName>,
    campaign: Option<&'a Campaign>,
}

use janitor_types::api::runner::ReasonResponse;

/// Get an assignment from the queue.
pub async fn get_assignment_raw(
    session: &reqwest::Client,
    credentials: &Credentials,
    my_url: Option<&Url>,
    base_url: &Url,
    node_name: &str,
    jenkins_build_url: Option<&Url>,
    codebase: Option<&CodebaseName>,
    campaign: Option<&Campaign>,
) -> Result<serde_json::Value, AssignmentError> {
    let assign_url = base_url
        .join("active-runs")
        .map_err(|e| AssignmentError::Failure(format!("Failed to build assignment URL: {}", e)))?;
    let build_arch = match get_build_arch() {
        Ok(arch) => arch,
        Err(e) => {
            return Err(AssignmentError::Failure(format!(
                "Failed to get build arch: {}",
                e
            )))
        }
    };
    let backchannel = my_url
        .map(|url| Backchannel::Http { url })
        .or_else(|| jenkins_build_url.map(|url| Backchannel::Jenkins { url }));
    let request = AssignmentRequest {
        node: node_name,
        archs: vec![build_arch],
        worker_link: jenkins_build_url.or(my_url),
        backchannel,
        codebase,
        campaign,
    };
    async fn send_assignment_request(
        session: reqwest::Client,
        assign_url: Url,
        credentials: &Credentials,
        request: &AssignmentRequest<'_>,
    ) -> Result<Response, ReqwestError> {
        let mut builder = session.post(assign_url);
        builder = credentials.set_credentials(builder);
        builder = builder.header("Content-Type", "application/json");
        log::debug!("Sending assignment request: {:?}", request);
        builder = builder.json(request);
        builder.send().await
    }
    let assignment = backoff::future::retry(ExponentialBackoff::default(), || async {
        let session = session.clone();
        let assign_url = assign_url.clone();
        match send_assignment_request(session, assign_url, credentials, &request).await {
            Ok(resp) => {
                if resp.status().as_u16() == StatusCode::CREATED {
                    let data = resp.json::<serde_json::Value>().await.map_err(|e| {
                        backoff::Error::Permanent(AssignmentError::Failure(format!(
                            "Failed to parse assignment response: {}",
                            e
                        )))
                    })?;
                    Ok(data)
                } else if resp.status().as_u16() == 503 {
                    let body = resp.json::<ReasonResponse>().await.map_err(|e| {
                        backoff::Error::Permanent(AssignmentError::Failure(format!(
                            "Failed to parse assignment response: {}",
                            e
                        )))
                    })?;
                    if body.reason == "queue empty" {
                        Err(backoff::Error::Permanent(AssignmentError::EmptyQueue))
                    } else {
                        Err(backoff::Error::transient(AssignmentError::Failure(
                            format!("Failed to get assignment: {:?}", body),
                        )))
                    }
                } else if resp.status().is_server_error() {
                    Err(backoff::Error::transient(AssignmentError::Failure(
                        format!("Failed to get assignment: {:?}", resp),
                    )))
                } else {
                    let status = resp.status();
                    let data = resp.text().await.map_err(|e| {
                        backoff::Error::permanent(AssignmentError::Failure(format!(
                            "Failed to read assignment response: {}",
                            e
                        )))
                    })?;
                    Err(backoff::Error::permanent(AssignmentError::Failure(
                        format!("{}: {}", status, data),
                    )))
                }
            }
            Err(e) => Err(backoff::Error::transient(AssignmentError::Failure(
                e.to_string(),
            ))),
        }
    })
    .await?;
    log::debug!("Got assignment: {:?}", assignment);
    Ok(assignment)
}

/// Get an assignment from the queue.
///
/// # Arguments
/// * `session` - A reqwest session.
/// * `credentials` - Credentials for the server.
/// * `my_url` - The URL of the worker.
/// * `base_url` - The base URL of the server.
/// * `node_name` - The name of the node.
/// * `jenkins_build_url` - The URL of the Jenkins build.
/// * `codebase` - Request an assignment for a specific codebase.
/// * `campaign` - Request an assignment for a specific campaign.
///
/// # Returns
///
/// An assignment.
pub async fn get_assignment(
    session: &reqwest::Client,
    credentials: &Credentials,
    my_url: Option<&Url>,
    base_url: &Url,
    node_name: &str,
    jenkins_build_url: Option<&Url>,
    codebase: Option<&CodebaseName>,
    campaign: Option<&Campaign>,
) -> Result<Assignment, AssignmentError> {
    let assignment = get_assignment_raw(
        session,
        credentials,
        my_url,
        base_url,
        node_name,
        jenkins_build_url,
        codebase,
        campaign,
    )
    .await?;
    serde_json::from_value(assignment)
        .map_err(|e| AssignmentError::Failure(format!("Failed to parse assignment: {}", e)))
}

pub struct Client {
    client: reqwest::Client,
    base_url: Url,
    credentials: Credentials,
}

pub enum Credentials {
    None,
    Bearer {
        token: String,
    },
    Basic {
        username: String,
        password: Option<String>,
    },
}

impl Credentials {
    fn set_credentials(&self, builder: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
        match self {
            Credentials::None => builder,
            Credentials::Basic { username, password } => {
                builder.basic_auth(username, password.as_ref())
            }
            Credentials::Bearer { token } => builder.bearer_auth(token),
        }
    }

    pub fn from_url(url: &Url) -> Self {
        let mut credentials = Credentials::None;
        if !url.username().is_empty() {
            let password = url.password().map(|p| p.to_string());
            credentials = Credentials::Basic {
                username: url.username().to_string(),
                password,
            };
        }
        credentials
    }

    /// Let Breezy use these credentials for `host`, so that pushes to the
    /// VCS stores behind the runner authenticate. Only Basic credentials
    /// are handed to Breezy.
    pub fn register_with_breezy(
        &self,
        host: url::Host<&str>,
    ) -> Result<(), Box<breezyshim::error::Error>> {
        let Credentials::Basic { username, password } = self else {
            return Ok(());
        };
        breezyshim::config::credential_store_registry().register_fallback(
            "janitor-worker",
            Box::new(WorkerCredentialStore {
                host: host.to_owned(),
                username: username.clone(),
                password: password.clone(),
            }),
        )?;
        Ok(())
    }
}

struct WorkerCredentialStore {
    host: url::Host<String>,
    username: String,
    password: Option<String>,
}

impl breezyshim::config::CredentialStore for WorkerCredentialStore {
    fn get_credentials(
        &self,
        scheme: &str,
        host: &str,
        port: Option<i64>,
        _user: Option<&str>,
        path: Option<&str>,
        realm: Option<&str>,
    ) -> breezyshim::Result<Option<breezyshim::config::Credentials>> {
        let matches = match &self.host {
            url::Host::Ipv6(ip) => host.parse::<std::net::Ipv6Addr>() == Ok(*ip),
            other => host == other.to_string(),
        };
        if !matches {
            return Ok(None);
        }
        Ok(Some(breezyshim::config::Credentials {
            scheme: Some(scheme.to_string()),
            username: Some(self.username.clone()),
            password: self.password.clone(),
            host: Some(host.to_string()),
            port,
            path: path.map(|p| p.to_string()),
            realm: realm.map(|r| r.to_string()),
            verify_certificates: Some(true),
        }))
    }
}

impl Client {
    pub fn new(
        base_url: Url,
        credentials: Credentials,
        user_agent: &str,
    ) -> Result<Self, Box<dyn std::error::Error + Send + Sync>> {
        let mut builder = reqwest::Client::builder();
        builder = builder.user_agent(user_agent);
        let client = builder
            .build()
            .map_err(|e| format!("Failed to create HTTP client: {}", e))?;
        Ok(Self {
            client,
            base_url,
            credentials,
        })
    }

    pub fn credentials(&self) -> &Credentials {
        &self.credentials
    }

    pub async fn get_assignment(
        &self,
        my_url: Option<&Url>,
        node_name: &str,
        jenkins_build_url: Option<&Url>,
        codebase: Option<&CodebaseName>,
        campaign: Option<&Campaign>,
    ) -> Result<Assignment, AssignmentError> {
        get_assignment(
            &self.client,
            &self.credentials,
            my_url,
            &self.base_url,
            node_name,
            jenkins_build_url,
            codebase,
            campaign,
        )
        .await
    }

    pub async fn get_assignment_raw(
        &self,
        my_url: Option<&Url>,
        node_name: &str,
        jenkins_build_url: Option<&Url>,
        codebase: Option<&CodebaseName>,
        campaign: Option<&Campaign>,
    ) -> Result<serde_json::Value, AssignmentError> {
        get_assignment_raw(
            &self.client,
            &self.credentials,
            my_url,
            &self.base_url,
            node_name,
            jenkins_build_url,
            codebase,
            campaign,
        )
        .await
    }

    pub async fn upload_results(
        &self,
        run_id: &RunId,
        metadata: &Metadata,
        output_directory: Option<&Path>,
    ) -> Result<FinishResponse, UploadFailure> {
        upload_results(
            &self.client,
            &self.credentials,
            &self.base_url,
            run_id,
            metadata,
            output_directory,
        )
        .await
    }
}

/// A multipart form ready to be uploaded, plus the set of filenames it contains.
#[derive(Debug)]
pub struct BundleInfo {
    pub form: Form,
    pub filenames: std::collections::HashSet<String>,
}

/// Build a multipart form containing `metadata` and every file directly under `directory`.
///
/// Files are attached as streaming parts so the whole bundle never has to be held in memory.
pub async fn bundle_results<'a>(
    metadata: &'a Metadata,
    directory: Option<&'a Path>,
) -> Result<BundleInfo, Box<dyn Error + Send + Sync>> {
    let mut form = Form::new();
    let mut filenames = std::collections::HashSet::new();

    let json_part = Part::text(serde_json::to_string(metadata)?)
        .file_name("result.json")
        .mime_str("application/json")?;
    form = form.part("metadata", json_part);

    if let Some(directory) = directory {
        let mut dir = tokio::fs::read_dir(directory).await?;
        while let Some(entry) = dir.next_entry().await? {
            if !entry.file_type().await?.is_file() {
                continue;
            }
            // read_dir yields bare basenames, which is what the runner requires.
            let file_name = entry
                .file_name()
                .into_string()
                .map_err(|name| format!("Output file name {:?} is not valid UTF-8", name))?;
            filenames.insert(file_name.clone());

            let file = tokio::fs::File::open(entry.path()).await?;
            let file_size = file.metadata().await?.len();
            let buffer_size = if file_size > 1024 * 1024 {
                64 * 1024
            } else {
                8 * 1024
            };

            let stream = tokio_util::io::ReaderStream::with_capacity(file, buffer_size);
            let body = reqwest::Body::wrap_stream(stream);
            let part = Part::stream_with_length(body, file_size)
                .file_name(file_name)
                .mime_str("application/octet-stream")?;
            form = form.part("file", part);
        }
    }

    Ok(BundleInfo { form, filenames })
}

#[derive(Debug)]
pub struct UploadFailure(String);

impl std::fmt::Display for UploadFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.0)
    }
}

impl std::error::Error for UploadFailure {}

/// How long sending a result may go without progress: connecting, or a
/// stretch of the upload in which no data is sent.
const FINISH_STALL_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(60);

/// Whether the body of a request is still being sent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BodyProgress {
    Sending,
    Sent,
}

/// A request body that reports every frame taken from it.
struct ProgressBody {
    inner: reqwest::Body,
    progress: tokio::sync::watch::Sender<BodyProgress>,
}

impl http_body::Body for ProgressBody {
    type Data = <reqwest::Body as http_body::Body>::Data;
    type Error = ReqwestError;

    fn poll_frame(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Option<Result<http_body::Frame<Self::Data>, Self::Error>>> {
        let frame = std::pin::Pin::new(&mut self.inner).poll_frame(cx);
        match &frame {
            std::task::Poll::Ready(Some(Ok(_))) if !self.inner.is_end_stream() => {
                self.progress.send_replace(BodyProgress::Sending);
            }
            std::task::Poll::Ready(Some(Ok(_))) | std::task::Poll::Ready(None) => {
                self.progress.send_replace(BodyProgress::Sent);
            }
            _ => {}
        }
        frame
    }

    fn is_end_stream(&self) -> bool {
        self.inner.is_end_stream()
    }

    fn size_hint(&self) -> http_body::SizeHint {
        self.inner.size_hint()
    }
}

/// Why [`send_until_stalled`] failed.
#[derive(Debug)]
enum SendFailure {
    Request(ReqwestError),
    /// Nothing was sent for the stall timeout.
    Stalled(std::time::Duration),
}

/// Send `request` with `send`, and give up once `stall_timeout` passes
/// without a frame of the body being sent, connecting included. Once the
/// body is sent, wait for the answer however long it takes, since the
/// runner stores the artifacts before it answers.
async fn send_until_stalled<F, Fut>(
    send: F,
    mut request: reqwest::Request,
    stall_timeout: std::time::Duration,
) -> Result<Response, SendFailure>
where
    F: Fn(reqwest::Request) -> Fut,
    Fut: std::future::Future<Output = Result<Response, ReqwestError>>,
{
    let (progress, mut watch) = tokio::sync::watch::channel(BodyProgress::Sending);
    let mut sent = match request.body_mut().take() {
        Some(inner) => {
            *request.body_mut() = Some(reqwest::Body::wrap(ProgressBody { inner, progress }));
            false
        }
        None => true,
    };
    let response = send(request);
    tokio::pin!(response);
    loop {
        tokio::select! {
            response = &mut response => return response.map_err(SendFailure::Request),
            changed = tokio::time::timeout(stall_timeout, watch.changed()), if !sent => {
                match changed {
                    Err(_) => return Err(SendFailure::Stalled(stall_timeout)),
                    Ok(Ok(())) => sent = *watch.borrow_and_update() == BodyProgress::Sent,
                    // The body was dropped, so nothing more is sent.
                    Ok(Err(_)) => sent = true,
                }
            }
        }
    }
}

fn send_error_to_backoff(e: reqwest::Error) -> backoff::Error<UploadFailure> {
    let failure = UploadFailure(format!("Error creating multipart: {}", e));
    // Request errors (connect, timeout, dropped connection) can pass on a retry; others would not.
    if e.is_request() {
        backoff::Error::transient(failure)
    } else {
        backoff::Error::permanent(failure)
    }
}

pub async fn upload_results(
    client: &reqwest::Client,
    credentials: &Credentials,
    base_url: &Url,
    run_id: &RunId,
    metadata: &Metadata,
    output_directory: Option<&Path>,
) -> Result<FinishResponse, UploadFailure> {
    upload_results_via(
        client,
        |request| client.execute(request),
        credentials,
        base_url,
        run_id,
        metadata,
        output_directory,
    )
    .await
}

/// Like [`upload_results`], but hands each built request to `send`.
async fn upload_results_via<F, Fut>(
    client: &reqwest::Client,
    send: F,
    credentials: &Credentials,
    base_url: &Url,
    run_id: &RunId,
    metadata: &Metadata,
    output_directory: Option<&Path>,
) -> Result<FinishResponse, UploadFailure>
where
    F: Fn(reqwest::Request) -> Fut,
    Fut: std::future::Future<Output = Result<Response, ReqwestError>>,
{
    backoff::future::retry(ExponentialBackoff::default(), || async {
        let finish_url = base_url
            .join(&format!("active-runs/{}/finish", run_id))
            .map_err(|e| UploadFailure(format!("Error building finish URL: {}", e)))?;
        log::info!("Uploading results to {}", &finish_url);
        let builder = client.post(finish_url);
        let builder = credentials.set_credentials(builder);
        log::debug!("Uploading results: {}", serde_json::to_string(metadata).unwrap());
        let bundle_info = bundle_results(metadata, output_directory)
            .await
            .map_err(|e| {
                backoff::Error::permanent(UploadFailure(format!("Error creating multipart: {}", e)))
            })?;
        let request = builder
            .multipart(bundle_info.form)
            .build()
            .map_err(send_error_to_backoff)?;
        let response = send_until_stalled(&send, request, FINISH_STALL_TIMEOUT)
            .await
            .map_err(|e| match e {
                SendFailure::Request(e) => send_error_to_backoff(e),
                SendFailure::Stalled(timeout) => backoff::Error::transient(UploadFailure(format!(
                    "Uploading the result made no progress for {:?}",
                    timeout
                ))),
            })?;

        match response.status() {
            StatusCode::NOT_FOUND => {
                let body = response.json::<ReasonResponse>().await.map_err(|e| {
                    backoff::Error::permanent(UploadFailure(format!(
                        "Error parsing 404 response: {}",
                        e
                    )))
                })?;
                Err(backoff::Error::permanent(UploadFailure(body.reason)))
            }
            StatusCode::BAD_GATEWAY | StatusCode::SERVICE_UNAVAILABLE => {
                let status = response.status();
                let text = response.text().await.map_err(|e| {
                    backoff::Error::transient(UploadFailure(format!(
                        "Error reading response text for {}: {}",
                        status,
                        e
                    )))
                })?;
                Err(backoff::Error::transient(UploadFailure(format!(
                    "RetriableResultUploadFailure: Unable to submit result: {}: {}",
                    text, status
                ))))
            }
            StatusCode::OK | StatusCode::CREATED => {
                let finish = response.json::<FinishResponse>().await.map_err(|e| {
                    backoff::Error::permanent(UploadFailure(format!(
                        "Error parsing response: {}",
                        e
                    )))
                })?;
                if output_directory.is_some() {
                    // Use the filenames we already collected during bundle creation
                    let local_filenames = &bundle_info.filenames;

                    let runner_filenames: std::collections::HashSet<_> =
                        finish.filenames.iter().cloned().collect();

                    if local_filenames != &runner_filenames {
                        log::warn!(
                        "Difference between local filenames and runner reported filenames: {:?} != {:?}",
                        local_filenames,
                        runner_filenames
                    );
                    }
                }

                Ok(finish)
            }
            _ => {
                let status = response.status();
                let text = response.text().await.map_err(|e| {
                    backoff::Error::permanent(UploadFailure(format!(
                        "Error reading response text for {}: {}",
                        status,
                        e
                    )))
                })?;
                log::warn!("Error uploading results: {}: {}", status, text);
                // 4xx means the runner rejected the request (e.g. 409
                // Conflict when the run was already stored); no point
                // retrying. 5xx and connection errors stay transient.
                if status.is_client_error() {
                    Err(backoff::Error::permanent(UploadFailure(format!(
                        "ResultUploadFailure: terminal {}: {}",
                        status, text
                    ))))
                } else {
                    Err(backoff::Error::transient(UploadFailure(format!(
                        "ResultUploadFailure: Unable to submit result: {}: {}",
                        text, status
                    ))))
                }
            }
        }
    }).await
}

pub async fn abort_run(client: &Client, run_id: &RunId, metadata: &Metadata, description: &str) {
    let mut metadata: Metadata = metadata.clone();
    metadata.code = Some("aborted".to_string());
    metadata.description = Some(description.to_string());
    metadata.finish_time = Some(chrono::Utc::now());

    match client.upload_results(run_id, &metadata, None).await {
        Ok(_) => {}
        Err(e) => {
            log::warn!("Result upload for abort of {} failed: {}", run_id, e);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{
        extract::{Path as AxumPath, State},
        http::StatusCode as AxumStatus,
        response::IntoResponse,
        routing::post,
        Json, Router,
    };
    use std::sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    };
    use tower::ServiceExt;

    #[test]
    fn worker_credential_store_only_answers_for_its_host() {
        use breezyshim::config::CredentialStore;
        let store = WorkerCredentialStore {
            host: url::Host::Domain("runner.example.com".to_string()),
            username: "worker1".to_string(),
            password: Some("secret".to_string()),
        };
        let creds = store
            .get_credentials("https", "runner.example.com", None, None, None, None)
            .unwrap()
            .unwrap();
        assert_eq!(creds.username.as_deref(), Some("worker1"));
        assert_eq!(creds.password.as_deref(), Some("secret"));
        assert!(store
            .get_credentials("https", "github.com", None, None, None, None)
            .unwrap()
            .is_none());
        for (host, asked) in [
            ("[2001:db8::1]", "2001:db8::1"),
            ("[::ffff:192.0.2.1]", "::ffff:c000:201"),
        ] {
            let store = WorkerCredentialStore {
                host: url::Host::parse(host).unwrap(),
                username: "worker1".to_string(),
                password: None,
            };
            let creds = store
                .get_credentials("https", asked, None, None, None, None)
                .unwrap()
                .unwrap();
            assert_eq!(creds.username.as_deref(), Some("worker1"));
        }
    }

    #[test]
    fn assignment_request_wire_format() {
        let url: Url = "http://worker.example.com:8080/".parse().unwrap();
        let codebase = CodebaseName::new("foo").unwrap();
        let request = AssignmentRequest {
            node: "node1",
            archs: vec!["amd64".to_string()],
            worker_link: Some(&url),
            backchannel: Some(Backchannel::Http { url: &url }),
            codebase: Some(&codebase),
            campaign: None,
        };
        assert_eq!(
            serde_json::to_value(&request).unwrap(),
            serde_json::json!({
                "node": "node1",
                "archs": ["amd64"],
                "worker_link": "http://worker.example.com:8080/",
                "backchannel": {"kind": "http", "url": "http://worker.example.com:8080/"},
                "codebase": "foo",
                "campaign": null,
            })
        );
    }

    #[test]
    fn assignment_request_without_backchannel() {
        let request = AssignmentRequest {
            node: "node1",
            archs: vec!["amd64".to_string()],
            worker_link: None,
            backchannel: None,
            codebase: None,
            campaign: None,
        };
        assert_eq!(
            serde_json::to_value(&request).unwrap(),
            serde_json::json!({
                "node": "node1",
                "archs": ["amd64"],
                "worker_link": null,
                "backchannel": null,
                "codebase": null,
                "campaign": null,
            })
        );
    }

    #[test]
    fn jenkins_backchannel_wire_format() {
        let url: Url = "https://jenkins.example.com/job/1/".parse().unwrap();
        assert_eq!(
            serde_json::to_value(Backchannel::Jenkins { url: &url }).unwrap(),
            serde_json::json!({"kind": "jenkins", "url": "https://jenkins.example.com/job/1/"})
        );
    }

    #[tokio::test]
    async fn bundle_results_without_directory_has_only_metadata() {
        let metadata = Metadata::default();
        let bundle = bundle_results(&metadata, None).await.unwrap();
        assert!(bundle.filenames.is_empty());
    }

    #[tokio::test]
    async fn bundle_results_with_empty_directory_has_only_metadata() {
        let tmp = tempfile::tempdir().unwrap();
        let metadata = Metadata::default();
        let bundle = bundle_results(&metadata, Some(tmp.path())).await.unwrap();
        assert!(bundle.filenames.is_empty());
    }

    #[tokio::test]
    async fn bundle_results_rejects_missing_directory() {
        let tmp = tempfile::tempdir().unwrap();
        let missing = tmp.path().join("missing");
        let metadata = Metadata::default();
        let err = bundle_results(&metadata, Some(&missing)).await.unwrap_err();
        let err = err.downcast_ref::<std::io::Error>().unwrap();
        assert_eq!(err.kind(), std::io::ErrorKind::NotFound);
    }

    #[tokio::test]
    async fn bundle_results_collects_regular_files_and_skips_directories() {
        let tmp = tempfile::tempdir().unwrap();
        tokio::fs::write(tmp.path().join("a.log"), b"aaa")
            .await
            .unwrap();
        tokio::fs::write(tmp.path().join("b.txt"), b"bbbb")
            .await
            .unwrap();
        tokio::fs::create_dir(tmp.path().join("subdir"))
            .await
            .unwrap();

        let metadata = Metadata::default();
        let bundle = bundle_results(&metadata, Some(tmp.path())).await.unwrap();

        let expected: std::collections::HashSet<String> =
            ["a.log", "b.txt"].iter().map(|s| s.to_string()).collect();
        assert_eq!(bundle.filenames, expected);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn bundle_results_rejects_non_utf8_filenames() {
        use std::os::unix::ffi::OsStrExt;
        let tmp = tempfile::tempdir().unwrap();
        let name = std::ffi::OsStr::from_bytes(b"bad\xff.log");
        tokio::fs::write(tmp.path().join(name), b"x").await.unwrap();

        let metadata = Metadata::default();
        let err = bundle_results(&metadata, Some(tmp.path()))
            .await
            .unwrap_err();
        assert_eq!(
            err.to_string(),
            "Output file name \"bad\\xFF.log\" is not valid UTF-8"
        );
    }

    #[derive(Clone)]
    struct MockState {
        status: AxumStatus,
        body: serde_json::Value,
        hits: Arc<AtomicUsize>,
    }

    async fn mock_finish(
        AxumPath(_run_id): AxumPath<RunId>,
        State(state): State<MockState>,
        _body: axum::body::Bytes,
    ) -> impl IntoResponse {
        state.hits.fetch_add(1, Ordering::SeqCst);
        (state.status, Json(state.body.clone()))
    }

    /// Run `upload_results` against a mock runner, driven with `oneshot`.
    async fn upload_to_mock(
        state: MockState,
        run_id: &str,
    ) -> Result<FinishResponse, UploadFailure> {
        let app = Router::new()
            .route("/active-runs/{run_id}/finish", post(mock_finish))
            .with_state(state);
        let send = |request: reqwest::Request| {
            let app = app.clone();
            async move {
                let request: axum::http::Request<reqwest::Body> = request.try_into()?;
                let response = app
                    .oneshot(request.map(axum::body::Body::new))
                    .await
                    .unwrap();
                let (parts, body) = response.into_parts();
                let body = axum::body::to_bytes(body, usize::MAX).await.unwrap();
                Ok(Response::from(axum::http::Response::from_parts(
                    parts, body,
                )))
            }
        };
        upload_results_via(
            &reqwest::Client::new(),
            send,
            &Credentials::None,
            &"http://runner.invalid/".parse().unwrap(),
            &RunId::new(run_id).unwrap(),
            &Metadata::default(),
            None,
        )
        .await
    }

    #[tokio::test]
    async fn upload_results_success_returns_parsed_json() {
        let hits = Arc::new(AtomicUsize::new(0));
        let state = MockState {
            status: AxumStatus::OK,
            body: serde_json::json!({
                "id": "run-1",
                "filenames": [],
                "logs": [],
                "artifacts": [],
                "result": {"code": "success"},
            }),
            hits: hits.clone(),
        };
        let result = upload_to_mock(state, "run-1")
            .await
            .expect("expected success");

        assert_eq!(
            result,
            FinishResponse {
                id: RunId::new("run-1").unwrap(),
                filenames: vec![],
                logs: vec![],
                artifacts: Some(vec![]),
                result: serde_json::json!({"code": "success"}),
            }
        );
        assert_eq!(hits.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn upload_results_4xx_is_permanent_and_not_retried() {
        let hits = Arc::new(AtomicUsize::new(0));
        let state = MockState {
            status: AxumStatus::CONFLICT,
            body: serde_json::json!({"reason": "already-processed"}),
            hits: hits.clone(),
        };
        let err = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            upload_to_mock(state, "run-2"),
        )
        .await
        .expect("should not exceed timeout, i.e. should not retry")
        .expect_err("4xx should surface as an error");

        assert!(
            err.to_string().contains("terminal"),
            "expected terminal error message, got: {}",
            err
        );
        assert_eq!(
            hits.load(Ordering::SeqCst),
            1,
            "4xx must not trigger a retry"
        );
    }

    #[tokio::test]
    async fn upload_results_404_is_permanent_with_reason() {
        let hits = Arc::new(AtomicUsize::new(0));
        let state = MockState {
            status: AxumStatus::NOT_FOUND,
            body: serde_json::json!({"reason": "unknown-run"}),
            hits: hits.clone(),
        };
        let err = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            upload_to_mock(state, "run-3"),
        )
        .await
        .expect("should not exceed timeout")
        .expect_err("404 should surface as an error");

        assert_eq!(err.to_string(), "unknown-run");
        assert_eq!(hits.load(Ordering::SeqCst), 1);
    }

    /// A runner app that reads the whole body, waits `answer_after`, then
    /// answers 200, driven with `oneshot` like [`upload_to_mock`].
    fn slow_runner(
        answer_after: std::time::Duration,
    ) -> impl Fn(
        reqwest::Request,
    ) -> std::pin::Pin<
        Box<dyn std::future::Future<Output = Result<Response, ReqwestError>>>,
    > {
        let app = Router::new().route(
            "/finish",
            post(move |body: axum::body::Bytes| async move {
                tokio::time::sleep(answer_after).await;
                body.len().to_string()
            }),
        );
        move |request: reqwest::Request| {
            let app = app.clone();
            Box::pin(async move {
                let request: axum::http::Request<reqwest::Body> = request.try_into()?;
                let response = app
                    .oneshot(request.map(axum::body::Body::new))
                    .await
                    .unwrap();
                let (parts, body) = response.into_parts();
                let body = axum::body::to_bytes(body, usize::MAX).await.unwrap();
                Ok(Response::from(axum::http::Response::from_parts(
                    parts, body,
                )))
            })
        }
    }

    /// A request whose body yields `chunks` pieces of 1 KiB, one every
    /// `interval`, then ends; or, with `then_hang`, never ends.
    fn paced_request(
        chunks: usize,
        interval: std::time::Duration,
        then_hang: bool,
    ) -> reqwest::Request {
        use futures::StreamExt;
        let pieces = futures::stream::iter(0..chunks).then(move |_| async move {
            tokio::time::sleep(interval).await;
            Ok::<_, std::io::Error>(vec![b'x'; 1024])
        });
        let body = if then_hang {
            reqwest::Body::wrap_stream(pieces.chain(futures::stream::pending()))
        } else {
            reqwest::Body::wrap_stream(pieces)
        };
        reqwest::Client::new()
            .post("http://runner.invalid/finish")
            .body(body)
            .build()
            .unwrap()
    }

    const STALL: std::time::Duration = std::time::Duration::from_millis(300);

    /// `future`'s output; panic if it takes more than 10 s.
    async fn within<T>(future: impl std::future::Future<Output = T>) -> T {
        tokio::time::timeout(std::time::Duration::from_secs(10), future)
            .await
            .expect("still running after 10 s")
    }

    #[tokio::test]
    async fn send_until_stalled_delivers_upload_that_keeps_moving() {
        // 12 pieces 100 ms apart: 1.2 s in all, four times the stall timeout.
        let response = within(send_until_stalled(
            slow_runner(std::time::Duration::ZERO),
            paced_request(12, std::time::Duration::from_millis(100), false),
            STALL,
        ))
        .await
        .expect("an upload that keeps moving is delivered");
        assert_eq!(response.text().await.unwrap(), (12 * 1024).to_string());
    }

    #[tokio::test]
    async fn send_until_stalled_waits_for_slow_answer() {
        // The whole body goes at once, the runner answers after 1 s.
        let response = within(send_until_stalled(
            slow_runner(std::time::Duration::from_secs(1)),
            paced_request(4, std::time::Duration::ZERO, false),
            STALL,
        ))
        .await
        .expect("the answer is awaited once the body is sent");
        assert_eq!(response.text().await.unwrap(), (4 * 1024).to_string());
    }

    #[tokio::test]
    async fn send_until_stalled_waits_without_body() {
        let request = reqwest::Client::new()
            .post("http://runner.invalid/finish")
            .build()
            .unwrap();
        assert!(request.body().is_none());
        let response = within(send_until_stalled(
            slow_runner(std::time::Duration::from_secs(1)),
            request,
            STALL,
        ))
        .await
        .expect("a request without a body waits for the answer");
        assert_eq!(response.text().await.unwrap(), "0");
    }

    #[tokio::test]
    async fn send_until_stalled_gives_up_on_stalled_upload() {
        let started = std::time::Instant::now();
        let err = within(send_until_stalled(
            slow_runner(std::time::Duration::ZERO),
            paced_request(2, std::time::Duration::from_millis(100), true),
            STALL,
        ))
        .await
        .expect_err("an upload that stops moving fails");
        assert!(matches!(err, SendFailure::Stalled(timeout) if timeout == STALL));
        // Two pieces, then one stall timeout, not more.
        assert!(started.elapsed() < std::time::Duration::from_secs(2));
    }

    #[tokio::test]
    async fn send_until_stalled_gives_up_on_connect() {
        // A connection that never comes up: nothing of the body is sent.
        let connecting = reqwest::Client::builder()
            .connector_layer(tower::layer::layer_fn(|_inner| {
                tower::service_fn(|_dst| async {
                    std::future::pending::<()>().await;
                    Err("unreachable".into())
                })
            }))
            .build()
            .unwrap();
        let err = within(send_until_stalled(
            |request| connecting.execute(request),
            paced_request(1, std::time::Duration::ZERO, false),
            STALL,
        ))
        .await
        .expect_err("a request that never starts sending fails");
        assert!(matches!(err, SendFailure::Stalled(timeout) if timeout == STALL));
    }

    #[tokio::test]
    async fn send_until_stalled_passes_request_errors_on() {
        let refused = |_request: reqwest::Request| async {
            Err(reqwest::Client::new().get("not a url").build().unwrap_err())
        };
        let err = within(send_until_stalled(
            refused,
            paced_request(1, std::time::Duration::ZERO, false),
            STALL,
        ))
        .await
        .expect_err("a request error is passed on");
        assert!(matches!(err, SendFailure::Request(e) if e.is_builder()));
    }

    #[tokio::test]
    async fn send_error_to_backoff_retries_request_errors_only() {
        use tokio::io::AsyncReadExt;

        let refusing = reqwest::Client::builder()
            .connector_layer(tower::layer::layer_fn(|_inner| {
                tower::service_fn(|_dst| async { Err("refused".into()) })
            }))
            .build()
            .unwrap();
        let refused = refusing
            .post("http://runner.invalid/")
            .send()
            .await
            .unwrap_err();

        // A runner that accepts the connection but never answers.
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let (_conn, _) = listener.accept().await.unwrap();
            tokio::time::sleep(std::time::Duration::from_secs(10)).await;
        });
        let timed_out = reqwest::Client::builder()
            .timeout(std::time::Duration::from_millis(500))
            .build()
            .unwrap()
            .post(format!("http://{}/", addr))
            .body("x")
            .send()
            .await
            .unwrap_err();

        // A runner that drops the connection part way through the upload.
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let (mut conn, _) = listener.accept().await.unwrap();
            let mut buf = vec![0u8; 4096];
            let _ = conn.read(&mut buf).await;
        });
        let dropped = reqwest::Client::new()
            .post(format!("http://{}/", addr))
            .body(vec![b'x'; 1024 * 1024])
            .send()
            .await
            .unwrap_err();

        assert!(timed_out.is_timeout());
        for e in [refused, timed_out, dropped] {
            assert!(e.is_request());
            assert!(matches!(
                send_error_to_backoff(e),
                backoff::Error::Transient {
                    retry_after: None,
                    ..
                }
            ));
        }

        let bad_url = refusing.post("not a url").build().unwrap_err();
        assert!(bad_url.is_builder());
        assert!(matches!(
            send_error_to_backoff(bad_url),
            backoff::Error::Permanent(_)
        ));
    }
}
