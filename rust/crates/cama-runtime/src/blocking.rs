//! Synchronous work kept off the async workers.

use std::fmt::Display;

/// Run `job` on the blocking pool. A panic comes back as an error naming `task`.
pub async fn offload<T, F>(task: &str, job: F) -> Result<T, String>
where
    T: Send + 'static,
    F: FnOnce() -> T + Send + 'static,
{
    tokio::task::spawn_blocking(job)
        .await
        .map_err(|error| format!("{task} task failed: {error}"))
}

/// Run a fallible `job` on the blocking pool and report its error as text.
pub async fn blocking<T, E, F>(task: &str, job: F) -> Result<T, String>
where
    T: Send + 'static,
    E: Display + Send + 'static,
    F: FnOnce() -> Result<T, E> + Send + 'static,
{
    offload(task, job).await?.map_err(|error| error.to_string())
}

/// [`blocking`], with `task` named in front of the job's own errors too.
pub async fn blocking_named<T, E, F>(task: &str, job: F) -> Result<T, String>
where
    T: Send + 'static,
    E: Display + Send + 'static,
    F: FnOnce() -> Result<T, E> + Send + 'static,
{
    blocking(task, job)
        .await
        .map_err(|error| format!("{task} failed: {error}"))
}
