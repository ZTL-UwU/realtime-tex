//! Processes and waiting. Natively this is `std::process` and blocking waits on threads. As
//! WebAssembly there are neither: the JavaScript around the core runs the engines, and whatever
//! waits is a future that `Session` polls (`UNITEX.md`).

pub use imp::*;

use crossbeam_channel::{Receiver, RecvTimeoutError};
use std::future::Future;
use std::time::Duration;

/// Natively a future of this crate blocks its thread and is ready at the first poll.
pub(crate) fn block_on<T>(f: impl Future<Output = T>) -> T {
    use std::task::{Context, Poll, Waker};
    let mut f = std::pin::pin!(f);
    loop {
        if let Poll::Ready(v) = f.as_mut().poll(&mut Context::from_waker(Waker::noop())) {
            return v;
        }
        imp::idle(Duration::from_millis(50));
    }
}

/// `rx.recv()`, or `rx.recv_timeout()` with a timeout.
#[cfg(not(target_family = "wasm"))]
pub(crate) async fn recv<T>(
    rx: &Receiver<T>,
    timeout: Option<Duration>,
) -> Result<T, RecvTimeoutError> {
    match timeout {
        None => rx.recv().map_err(|_| RecvTimeoutError::Disconnected),
        Some(t) => rx.recv_timeout(t),
    }
}

#[cfg(target_family = "wasm")]
pub(crate) async fn recv<T>(
    rx: &Receiver<T>,
    timeout: Option<Duration>,
) -> Result<T, RecvTimeoutError> {
    use crossbeam_channel::TryRecvError;
    use std::task::Poll;
    let until = timeout.map(|t| std::time::Instant::now() + t);
    std::future::poll_fn(|_| match rx.try_recv() {
        Ok(v) => Poll::Ready(Ok(v)),
        Err(TryRecvError::Disconnected) => Poll::Ready(Err(RecvTimeoutError::Disconnected)),
        Err(TryRecvError::Empty) if until.is_some_and(|u| std::time::Instant::now() >= u) => {
            Poll::Ready(Err(RecvTimeoutError::Timeout))
        }
        Err(TryRecvError::Empty) => Poll::Pending,
    })
    .await
}

#[cfg(not(target_family = "wasm"))]
mod imp {
    pub(crate) use std::env::{join_paths, split_paths};
    pub(crate) use std::fs::canonicalize;
    pub use std::process::*;

    pub(crate) fn idle(_: std::time::Duration) {}

    pub fn temp_dir() -> std::path::PathBuf {
        std::env::temp_dir()
    }
}

#[cfg(target_family = "wasm")]
mod imp {
    use std::collections::BTreeMap;
    use std::ffi::{OsStr, OsString};
    use std::io::{self, Read, Write};
    use std::path::{Path, PathBuf};
    use std::time::Duration;

    #[link(wasm_import_module = "rtex")]
    extern "C" {
        /// Starts what the JSON `{program, args, cwd, env}` describes. Negative: there is none.
        fn host_spawn(spec: *const u8, len: usize) -> i32;
        /// One request to a live engine, or bytes for the standard input of anything else.
        fn host_write(id: i32, data: *const u8, len: usize) -> i32;
        /// -1 while it runs, -2 when it was killed, else the exit code.
        fn host_status(id: i32) -> i32;
        fn host_kill(id: i32);
        /// Kills it after so long. The core cannot, while an engine works in its thread.
        fn host_limit(id: i32, ms: f64);
        /// Runs a live engine until its next frame. The frame's length, -1 at the end of the
        /// stream, -2 when the time is over (the engine is dead then).
        fn host_frame(id: i32, timeout_ms: f64) -> i32;
        /// Length of what `host_take` copies: 0 the last frame, 1 stdout, 2 stderr.
        fn host_len(id: i32, what: i32) -> i32;
        fn host_take(id: i32, what: i32, to: *mut u8);
        /// The core has nothing to do for up to `ms`: other engines may run.
        fn host_idle(ms: f64);
    }

    pub(crate) fn idle(d: Duration) {
        unsafe { host_idle(d.as_secs_f64() * 1000.0) }
    }

    pub fn temp_dir() -> PathBuf {
        std::env::var_os("TMPDIR").map_or_else(|| "/tmp".into(), PathBuf::from)
    }

    pub fn id() -> u32 {
        1
    }

    /// `std::env` has these three only where there are processes and symbolic links.
    pub(crate) fn split_paths<S: AsRef<OsStr> + ?Sized>(s: &S) -> impl Iterator<Item = PathBuf> {
        let s = s.as_ref().to_string_lossy().into_owned();
        let dirs: Vec<PathBuf> = s.split(':').map(PathBuf::from).collect();
        dirs.into_iter()
    }

    pub(crate) fn join_paths<T: AsRef<OsStr>>(
        dirs: impl IntoIterator<Item = T>,
    ) -> Result<OsString, std::fmt::Error> {
        let mut all = OsString::new();
        for (i, d) in dirs.into_iter().enumerate() {
            if i > 0 {
                all.push(":");
            }
            all.push(d);
        }
        Ok(all)
    }

    pub(crate) fn canonicalize(p: &Path) -> io::Result<PathBuf> {
        use std::path::Component;
        std::fs::metadata(p)?;
        let mut out = PathBuf::from("/");
        for c in p.components() {
            match c {
                Component::ParentDir => {
                    out.pop();
                }
                Component::Normal(n) => out.push(n),
                _ => {}
            }
        }
        Ok(out)
    }

    fn take(id: i32, what: i32) -> Vec<u8> {
        let n = unsafe { host_len(id, what) }.max(0) as usize;
        let mut v = Vec::with_capacity(n);
        // the host fills exactly `n` bytes
        unsafe {
            host_take(id, what, v.as_mut_ptr());
            v.set_len(n);
        }
        v
    }

    #[derive(Debug, Clone, Copy)]
    pub enum Stdio {
        Piped,
        Null,
    }
    impl Stdio {
        pub fn piped() -> Stdio {
            Stdio::Piped
        }
        pub fn null() -> Stdio {
            Stdio::Null
        }
    }

    #[derive(Debug, Clone)]
    pub struct Command {
        program: OsString,
        args: Vec<OsString>,
        cwd: Option<PathBuf>,
        /// `None` takes a variable away.
        env: BTreeMap<OsString, Option<OsString>>,
    }

    impl Command {
        pub fn new(program: impl AsRef<OsStr>) -> Command {
            Command {
                program: program.as_ref().into(),
                args: Vec::new(),
                cwd: None,
                env: BTreeMap::new(),
            }
        }
        pub fn arg(&mut self, a: impl AsRef<OsStr>) -> &mut Command {
            self.args.push(a.as_ref().into());
            self
        }
        pub fn args<S: AsRef<OsStr>>(&mut self, a: impl IntoIterator<Item = S>) -> &mut Command {
            for x in a {
                self.arg(x);
            }
            self
        }
        pub fn env(&mut self, k: impl AsRef<OsStr>, v: impl AsRef<OsStr>) -> &mut Command {
            self.env.insert(k.as_ref().into(), Some(v.as_ref().into()));
            self
        }
        pub fn env_remove(&mut self, k: impl AsRef<OsStr>) -> &mut Command {
            self.env.insert(k.as_ref().into(), None);
            self
        }
        pub fn current_dir(&mut self, d: impl AsRef<Path>) -> &mut Command {
            self.cwd = Some(d.as_ref().into());
            self
        }
        pub fn stdin(&mut self, _: Stdio) -> &mut Command {
            self
        }
        pub fn stdout(&mut self, _: Stdio) -> &mut Command {
            self
        }
        pub fn stderr(&mut self, _: Stdio) -> &mut Command {
            self
        }
        pub fn spawn(&mut self) -> io::Result<Child> {
            let s = |x: &OsStr| x.to_string_lossy().into_owned();
            let mut env: BTreeMap<OsString, OsString> = std::env::vars_os().collect();
            for (k, v) in &self.env {
                match v {
                    Some(v) => env.insert(k.clone(), v.clone()),
                    None => env.remove(k),
                };
            }
            let spec = serde_json::json!({
                "program": s(&self.program),
                "args": self.args.iter().map(|a| s(a)).collect::<Vec<_>>(),
                "cwd": self.cwd.as_ref().map(|d| s(d.as_os_str())),
                "env": env.iter().map(|(k, v)| (s(k), s(v))).collect::<BTreeMap<_, _>>(),
            })
            .to_string();
            let id = unsafe { host_spawn(spec.as_ptr(), spec.len()) };
            if id < 0 {
                return Err(io::Error::new(
                    io::ErrorKind::NotFound,
                    format!("there is no {}", s(&self.program)),
                ));
            }
            Ok(Child {
                id,
                stdin: Some(ChildStdin(id)),
                stdout: Some(ChildStdout(id)),
            })
        }
        pub fn output(&mut self) -> io::Result<Output> {
            self.spawn()?.wait_with_output()
        }
        pub fn status(&mut self) -> io::Result<ExitStatus> {
            self.spawn()?.wait()
        }
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub struct ExitStatus(i32);
    impl ExitStatus {
        pub fn success(&self) -> bool {
            self.0 == 0
        }
        pub fn code(&self) -> Option<i32> {
            (self.0 >= 0).then_some(self.0)
        }
    }
    impl std::fmt::Display for ExitStatus {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            match self.code() {
                Some(c) => write!(f, "exit status: {c}"),
                None => write!(f, "killed"),
            }
        }
    }

    #[derive(Debug, Clone)]
    pub struct Output {
        pub status: ExitStatus,
        pub stdout: Vec<u8>,
        pub stderr: Vec<u8>,
    }

    #[derive(Debug)]
    pub struct ChildStdin(i32);
    impl ChildStdin {
        pub fn try_clone(&self) -> io::Result<ChildStdin> {
            Ok(ChildStdin(self.0))
        }
    }
    impl Write for ChildStdin {
        fn write(&mut self, b: &[u8]) -> io::Result<usize> {
            match unsafe { host_write(self.0, b.as_ptr(), b.len()) } {
                n if n < 0 => Err(io::ErrorKind::BrokenPipe.into()),
                _ => Ok(b.len()),
            }
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    #[derive(Debug)]
    pub struct ChildStdout(i32);
    impl Read for ChildStdout {
        fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
            Err(io::ErrorKind::Unsupported.into())
        }
    }

    #[derive(Debug)]
    pub struct Child {
        id: i32,
        pub stdin: Option<ChildStdin>,
        pub stdout: Option<ChildStdout>,
    }
    impl Child {
        pub fn id(&self) -> u32 {
            self.id as u32
        }
        pub fn try_wait(&mut self) -> io::Result<Option<ExitStatus>> {
            let s = unsafe { host_status(self.id) };
            Ok((s != -1).then_some(ExitStatus(s)))
        }
        pub fn wait(&mut self) -> io::Result<ExitStatus> {
            loop {
                if let Some(s) = self.try_wait()? {
                    return Ok(s);
                }
                idle(Duration::from_millis(50));
            }
        }
        pub fn kill(&mut self) -> io::Result<()> {
            unsafe { host_kill(self.id) };
            Ok(())
        }
        pub(crate) fn kill_after(&self, limit: Duration) {
            unsafe { host_limit(self.id, limit.as_secs_f64() * 1000.0) }
        }
        pub fn wait_with_output(mut self) -> io::Result<Output> {
            let status = self.wait()?;
            Ok(Output {
                status,
                stdout: take(self.id, 1),
                stderr: take(self.id, 2),
            })
        }
        pub(crate) fn output_so_far(&self) -> Vec<u8> {
            take(self.id, 1)
        }
        /// The next frame of a live engine: `Ok(None)` when the time is over.
        pub(crate) fn frame(id: u32, timeout: Duration) -> Option<io::Result<Vec<u8>>> {
            match unsafe { host_frame(id as i32, timeout.as_secs_f64() * 1000.0) } {
                -2 => None,
                n if n < 0 => Some(Err(io::ErrorKind::UnexpectedEof.into())),
                _ => Some(Ok(take(id as i32, 0))),
            }
        }
    }
}
