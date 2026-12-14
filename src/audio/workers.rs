// SPDX-FileCopyrightText: 2026  Amberol contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Thread pools for blocking work that must not run on the main thread.
//!
//! Every pool is created on first use, and shared for the lifetime of the
//! application. Use [`spawn`] when the result is needed on the main thread,
//! and [`run`] for work whose result does not matter.

use std::{future::Future, sync::OnceLock};

use gtk::glib;
use log::warn;

#[derive(Clone, Copy, Debug)]
pub enum Pool {
    /// Reading song metadata and walking folders.
    ///
    /// This is mostly waiting on I/O, which can be slow on network file
    /// systems, so we run many tasks at the same time.
    Songs,
    /// Loading and caching cover art.
    ///
    /// Decoding large covers needs a lot of memory, so we limit the number
    /// of covers we load at the same time.
    Covers,
    /// Writing cache files.
    ///
    /// The pool has a single thread, so writes happen in the order in which
    /// they were scheduled, and an older state never replaces a newer one.
    Serial,
}

impl Pool {
    fn thread_pool(self) -> &'static glib::ThreadPool {
        static SONGS: OnceLock<glib::ThreadPool> = OnceLock::new();
        static COVERS: OnceLock<glib::ThreadPool> = OnceLock::new();
        static SERIAL: OnceLock<glib::ThreadPool> = OnceLock::new();

        let n_cpus = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(4);

        let (cell, n_threads) = match self {
            Pool::Songs => (&SONGS, n_cpus.clamp(4, 16)),
            Pool::Covers => (&COVERS, n_cpus.clamp(1, 4)),
            Pool::Serial => (&SERIAL, 1),
        };

        cell.get_or_init(|| {
            glib::ThreadPool::shared(Some(n_threads as u32))
                .unwrap_or_else(|e| panic!("Unable to create the {:?} thread pool: {}", self, e))
        })
    }
}

/// Runs `func` on a thread of `pool`.
///
/// The work is scheduled immediately, not when the returned future is first
/// polled, so many tasks can run in parallel; the future resolves on the
/// calling thread's main context, with `None` if the task could not be
/// scheduled or panicked.
pub fn spawn<T, F>(pool: Pool, func: F) -> impl Future<Output = Option<T>>
where
    T: Send + 'static,
    F: FnOnce() -> T + Send + 'static,
{
    let task = pool.thread_pool().push_future(func);

    async move {
        match task {
            Ok(task) => match task.await {
                Ok(res) => Some(res),
                Err(_) => {
                    warn!("A task on the {pool:?} thread pool panicked");
                    None
                }
            },
            Err(e) => {
                warn!("Unable to schedule a task on the {pool:?} thread pool: {e}");
                None
            }
        }
    }
}

/// Runs `func` on a thread of `pool`, without waiting for it.
pub fn run<F>(pool: Pool, func: F)
where
    F: FnOnce() + Send + 'static,
{
    if let Err(e) = pool.thread_pool().push(func) {
        warn!("Unable to schedule a task on the {pool:?} thread pool: {e}");
    }
}
