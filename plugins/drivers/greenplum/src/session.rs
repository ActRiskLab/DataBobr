//! Connections pinned to a host session (an editor tab).
//!
//! `execute_query_batch` already runs every statement of one batch on a
//! single pooled connection, so `BEGIN … COMMIT` inside a script works.
//! What did not work is the workflow the transaction exists for: run
//! `BEGIN`, inspect, run the changes, verify them, and only then `COMMIT`,
//! each as its own run. Between runs the connection went back to the pool,
//! so the next run could land on a different one and the transaction was
//! stranded.
//!
//! When the host sends a `session_id`, a batch that leaves a transaction
//! open keeps its connection here until the session commits, rolls back,
//! closes, or goes idle. The pool recycles with `RecyclingMethod::Fast`,
//! which resets nothing, so a pinned connection is always rolled back
//! before it goes back to the pool — otherwise the next borrower would
//! inherit the transaction and its locks.
//!
//! Each session has its own lock, held for a whole run, so two overlapping
//! calls for one session run one after the other on the same connection
//! instead of each taking a fresh one.

use std::collections::HashMap;
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use deadpool_postgres::Client;
use tokio::sync::{Mutex, OwnedMutexGuard};

/// A pooled client held between batches because the session that owns it
/// left an explicit transaction open or established session-local state
/// (such as a non-transaction `CREATE TEMP TABLE` or session `SET`).
pub struct PinnedSession {
    pub client: Client,
    last_used: Instant,
    pub in_transaction: bool,
    pub has_session_state: bool,
}

/// A session's pinned connection, if any. Holding the guard serializes runs.
#[derive(Default)]
pub struct Slot(Option<PinnedSession>);

/// A slot dropped while still holding a connection closes it rather than
/// returning it to the pool, where the next borrower would inherit its
/// transaction or temp tables.
impl Drop for Slot {
    fn drop(&mut self) {
        if let Some(pinned) = self.0.take() {
            drop(Client::take(pinned.client));
        }
    }
}

impl Slot {
    /// Take the pinned connection; the caller must [`Slot::pin`] it again or end its session.
    pub fn take(&mut self) -> Option<Client> {
        self.0.take().map(|s| s.client)
    }

    /// Take the full [`PinnedSession`] state (client + transaction/session flags).
    pub fn take_pinned(&mut self) -> Option<PinnedSession> {
        self.0.take()
    }

    /// Pin `client` until the session ends its open transaction.
    pub fn pin(&mut self, client: Client) {
        self.pin_session(client, true, false);
    }

    /// Pin `client` with explicit transaction and session-state flags.
    pub fn pin_session(&mut self, client: Client, in_transaction: bool, has_session_state: bool) {
        self.0 = Some(PinnedSession {
            client,
            last_used: Instant::now(),
            in_transaction,
            has_session_state,
        });
    }
}

/// A pinned connection holds its transaction's locks until the session ends
/// it. An abandoned session would hold them indefinitely, so one untouched
/// for this long is rolled back and released by the periodic
/// [`sweep_idle`].
const MAX_IDLE: Duration = Duration::from_secs(30 * 60);

type SessionMap = HashMap<String, Arc<Mutex<Slot>>>;

fn sessions() -> &'static Mutex<SessionMap> {
    static SESSIONS: OnceLock<Mutex<SessionMap>> = OnceLock::new();
    SESSIONS.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Cleanup SQL statements executed in order before returning a session's
/// connection to the shared pool: `ROLLBACK` first (when a transaction is
/// open — `DISCARD TEMP` cannot run inside a transaction block), then
/// `DISCARD TEMP` so temp tables never leak across pooled tabs.
pub(crate) fn release_cleanup_statements(
    in_transaction: bool,
    discard_temp: bool,
) -> Vec<&'static str> {
    let mut stmts = Vec::with_capacity(2);
    if in_transaction {
        stmts.push("ROLLBACK");
    }
    if discard_temp {
        stmts.push("DISCARD TEMP");
    }
    stmts
}

/// End any open transaction and optionally run `DISCARD TEMP` before the
/// client returns to the pool. If any cleanup statement fails, the underlying
/// client is detached and closed (`Client::take`) rather than returned dirty.
pub async fn release_client(client: Client, in_transaction: bool, discard_temp: bool) {
    for stmt in release_cleanup_statements(in_transaction, discard_temp) {
        if let Err(e) = client.batch_execute(stmt).await {
            log::warn!("{stmt} while releasing a pinned session failed: {e}");
            drop(Client::take(client));
            return;
        }
    }
}

/// End the transaction and clean up temporary tables before the client goes
/// back to the pool.
pub async fn rollback_and_release(client: Client) {
    release_client(client, true, true).await;
}

/// Drop temporary tables before returning a non-transaction connection to the
/// pool.
pub async fn discard_temp_and_release(client: Client) {
    release_client(client, false, true).await;
}

/// Lock `session_id`'s slot, waiting for any run already holding it.
pub async fn lock(session_id: &str) -> OwnedMutexGuard<Slot> {
    let slot = sessions()
        .lock()
        .await
        .entry(session_id.to_string())
        .or_default()
        .clone();
    slot.lock_owned().await
}

/// Roll back and release every session idle past [`MAX_IDLE`], and forget
/// slots nothing holds. A slot in use by a run is skipped.
pub async fn sweep_idle() {
    let mut expired: Vec<PinnedSession> = Vec::new();
    let mut expired_session_ids = Vec::new();
    {
        let now = Instant::now();
        let mut map = sessions().lock().await;
        map.retain(|key, slot| {
            let Ok(mut guard) = slot.try_lock() else {
                return true;
            };
            if guard
                .0
                .as_ref()
                .is_some_and(|s| now.duration_since(s.last_used) > MAX_IDLE)
            {
                expired.extend(guard.take_pinned());
                expired_session_ids.push(key.clone());
            }
            // Only the map holds it and nothing is pinned, so nobody can be waiting on it.
            guard.0.is_some() || Arc::strong_count(slot) > 1
        });
    }

    if expired.is_empty() {
        return;
    }
    log::info!(
        "Releasing {} pinned session(s) idle for over {} minutes",
        expired.len(),
        MAX_IDLE.as_secs() / 60
    );
    for pinned in expired {
        release_client(pinned.client, pinned.in_transaction, true).await;
    }
    // Clear the copy-session query tracker for each swept session (#220 item 5).
    for sid in &expired_session_ids {
        crate::handlers::copy::clear_copy_session_query(sid);
    }
}

/// End the transaction pinned to `session_id` with `statement` (`COMMIT` or
/// `ROLLBACK`), after any run still in flight for it finishes, and release
/// the connection. A session with no open transaction is left untouched.
///
/// A connection whose `COMMIT` or `ROLLBACK` failed is closed rather than
/// returned to the pool. PostgreSQL has ended the transaction anyway (a
/// failed `COMMIT` rolls it back), so the session has none left either way.
/// Before returning a clean connection to the pool, `DISCARD TEMP` is run so
/// temporary tables never leak across pooled tabs.
pub async fn end_transaction(session_id: &str, statement: &str) -> Result<(), String> {
    let mut guard = lock(session_id).await;
    let Some(pinned) = guard.take_pinned() else {
        return Ok(());
    };
    if !pinned.in_transaction {
        // Pinned only for non-transaction session state (e.g. temp tables);
        // there is no transaction to end, so keep it pinned for this tab.
        guard.pin_session(pinned.client, false, pinned.has_session_state);
        return Ok(());
    }
    let exec_result = pinned.client.batch_execute(statement).await;
    crate::handlers::copy::clear_copy_session_query(session_id);
    match exec_result {
        Ok(()) => {
            release_client(pinned.client, false, true).await;
            Ok(())
        }
        Err(e) => {
            drop(Client::take(pinned.client));
            Err(crate::client::format_pg_error(&e))
        }
    }
}

/// Whether `session_id` holds an open transaction. A connection may also be
/// pinned solely for non-transaction session state (e.g. `CREATE TEMP TABLE`),
/// in which case this returns `false`.
pub async fn in_transaction(session_id: &str) -> bool {
    // Read without creating a slot for an id the plugin never saw.
    let slot = sessions().lock().await.get(session_id).cloned();
    match slot {
        Some(slot) => slot
            .lock_owned()
            .await
            .0
            .as_ref()
            .is_some_and(|p| p.in_transaction),
        None => false,
    }
}

/// Roll back any open transaction, run `DISCARD TEMP`, and release the
/// connection pinned to `session_id`, if any, after any run still in flight
/// for it finishes.
pub async fn release(session_id: &str) {
    let pinned = lock(session_id).await.take_pinned();
    if let Some(pinned) = pinned {
        log::info!("Releasing pinned session {session_id}");
        release_client(pinned.client, pinned.in_transaction, true).await;
    }
}

/// Roll back and release every pinned connection (running `DISCARD TEMP`), so
/// shutdown leaves no transaction or temp table open on the server. A session
/// a run still holds is skipped rather than waited for; its connection closes
/// with the process.
pub async fn release_all() {
    let mut pinned_sessions: Vec<PinnedSession> = Vec::new();
    let mut session_ids: Vec<String> = Vec::new();
    // A busy slot stays in the map, so the run holding it can still pin into a tracked slot.
    sessions()
        .lock()
        .await
        .retain(|key, slot| match slot.try_lock() {
            Ok(mut guard) => {
                pinned_sessions.extend(guard.take_pinned());
                session_ids.push(key.clone());
                false
            }
            Err(_) => true,
        });

    // Clear the copy-session query tracker for each released session (#220 item 5).
    for sid in &session_ids {
        crate::handlers::copy::clear_copy_session_query(sid);
    }

    if pinned_sessions.is_empty() {
        return;
    }
    log::info!("Releasing {} pinned session(s)", pinned_sessions.len());
    for pinned in pinned_sessions {
        release_client(pinned.client, pinned.in_transaction, true).await;
    }
}

#[cfg(test)]
#[path = "session_tests.rs"]
mod session_tests;
