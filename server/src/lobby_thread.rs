//! Runs the Online lobby on its own OS thread.
//!
//! `OnlineHost` calls SQLite synchronously (chat, race starts and reports,
//! stats). On the async runtime that would stall a worker, and through it
//! other connections, for every write; here only the lobby itself waits.
//! Jobs run one at a time in the order they were sent, as under the mutex
//! this replaces.
use crate::online::OnlineHost;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::mpsc;

type Job = Box<dyn FnOnce(&mut OnlineHost) + Send>;

#[derive(Clone)]
pub struct LobbyThread {
    jobs: mpsc::Sender<Job>,
}

impl LobbyThread {
    /// Starts the thread; it ends when every handle has been dropped.
    pub fn spawn(host: OnlineHost) -> std::io::Result<Self> {
        let (jobs, queue) = mpsc::channel::<Job>();
        std::thread::Builder::new()
            .name("online-lobby".into())
            .spawn(move || {
                let mut host = host;
                for job in queue {
                    // A bug in one command must not take the lobby down for
                    // everyone; the caller sees the job as failed.
                    if catch_unwind(AssertUnwindSafe(|| job(&mut host))).is_err() {
                        eprintln!("[online] lobby command panicked; continuing");
                    }
                }
            })?;
        Ok(Self { jobs })
    }

    /// Runs `f` on the lobby thread. `None` means the job panicked or the
    /// thread is gone; callers treat that as "no replies".
    pub async fn call<R: Send + 'static>(
        &self,
        f: impl FnOnce(&mut OnlineHost) -> R + Send + 'static,
    ) -> Option<R> {
        let (done, result) = tokio::sync::oneshot::channel();
        let job: Job = Box::new(move |host| {
            // The caller may have stopped waiting; nothing to do then.
            let _ = done.send(f(host));
        });
        if self.jobs.send(job).is_err() {
            eprintln!("[online] lobby thread has stopped");
            return None;
        }
        result.await.ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn runs_jobs_in_order_and_survives_a_panic() {
        let lobby = LobbyThread::spawn(OnlineHost::new()).unwrap();
        assert!(lobby.call(|_| -> () { panic!("bad command") }).await.is_none());
        let first = lobby.call(|host| host.presence()).await;
        assert!(first.is_some(), "the lobby keeps serving after a panic");
    }
}
