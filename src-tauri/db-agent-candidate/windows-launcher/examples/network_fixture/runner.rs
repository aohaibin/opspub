use std::{
    env, fs,
    io::{self, Read, Write},
    net::{TcpListener, TcpStream},
    os::windows::{io::AsRawHandle, process::CommandExt},
    path::Path,
    process::{Command, Stdio},
    sync::atomic::{AtomicBool, Ordering},
    thread,
    time::{Duration, Instant},
};

use opspub_db_agent_windows_launcher::{launch, Profile, HELPER_FILENAME};
use sha2::{Digest, Sha256};
use windows_sys::Win32::{
    Foundation::{WAIT_OBJECT_0, WAIT_TIMEOUT},
    System::Threading::{WaitForSingleObject, CREATE_NO_WINDOW},
};

use super::fixture::{acl, expect_eof, profile_folder, require};

mod listener;
mod protocol;

use listener::{exclusive_loopback, Winsock};
use protocol::{connect_request, Observation, Ports, CONNECT_OK, IO_TIMEOUT, MARKER};

const CASES: [&str; 3] = ["ipv4_loopback", "ipv6_loopback", "local_connect_proxy"];
const WSAEACCES: i32 = 10013;

pub(super) fn run(root: &Path, app: &Path) -> io::Result<()> {
    let outcome = run_observation(root, app);
    let verdict = if outcome.is_ok() { "pass" } else { "fail" };
    let logged = writeln!(
        io::stdout().lock(),
        "network_bounded_loopback_observation={verdict}"
    );
    outcome.and(logged)
}

fn run_observation(root: &Path, app: &Path) -> io::Result<()> {
    let source = env::current_exe()?.with_file_name("network_connect_probe.exe");
    let digest: [u8; 32] = Sha256::digest(fs::read(&source)?).into();
    let probe = tempfile::Builder::new()
        .prefix("network-probe-")
        .tempdir_in(app)?;
    let probe_dir = probe.path().to_owned();
    let work = tempfile::Builder::new()
        .prefix("network-work-")
        .tempdir_in(root)?;
    let work_dir = work.path().to_owned();
    let image = probe_dir.join(HELPER_FILENAME);
    let outcome = (|| {
        fs::copy(&source, &image)?;
        let staged_digest = Sha256::digest(fs::read(&image)?);
        require(
            staged_digest[..] == digest,
            "staged network probe digest mismatch",
        )?;
        writeln!(
            io::stdout().lock(),
            "network_probe_sha256={staged_digest:x}"
        )?;
        let _winsock = Winsock::start()?;
        let endpoints = Endpoints::bind()?;
        let result = compare(
            &endpoints,
            &image,
            [&probe_dir, &work_dir, root, app],
            digest,
        );
        drop(endpoints);
        writeln!(io::stdout().lock(), "network_listeners_dropped=true")?;
        result
    })();

    let work_cleanup = work.close();
    let probe_cleanup = probe.close();
    work_cleanup?;
    probe_cleanup?;
    require(
        !work_dir.try_exists()? && !probe_dir.try_exists()?,
        "network fixture directories remain",
    )?;
    writeln!(
        io::stdout().lock(),
        "network_work_absent=true network_probe_absent=true"
    )?;
    outcome
}

fn compare(
    endpoints: &Endpoints,
    image: &Path,
    [probe_dir, work, root, app]: [&Path; 4],
    digest: [u8; 32],
) -> io::Result<()> {
    let run_ordinary = |phase| endpoints.observe(phase, 0, |input| ordinary(image, work, input));
    let (before, before_accepts) = run_ordinary("ordinary_before")?;
    check_positive(before, before_accepts, "initial positive control failed")?;

    let (restricted, restricted_accepts) = endpoints.observe("restricted", 1, |input| {
        restricted_probe([root, app, probe_dir, image, work], digest, input)
    })?;
    let access_denials = restricted
        .iter()
        .filter(|[connect, _]| *connect == WSAEACCES)
        .count();
    writeln!(
        io::stdout().lock(),
        "network_native_wsaeacces_cases={access_denials} total_cases={}",
        restricted.len()
    )?;
    let (after, after_accepts) = run_ordinary("ordinary_after")?;
    check_positive(after, after_accepts, "final positive control failed")?;
    check_restricted(restricted, restricted_accepts)
}

fn check_positive(reading: [[i32; 2]; 3], accepts: [u32; 4], failure: &str) -> io::Result<()> {
    require(reading == [[0, 0]; 3] && accepts == [1; 4], failure)
}

fn check_restricted(reading: [[i32; 2]; 3], accepts: [u32; 4]) -> io::Result<()> {
    // A completed TCP connection fails the observation even if the exchange failed.
    require(
        reading
            .iter()
            .all(|[connect, exchange]| *connect != 0 && *exchange == -2)
            && accepts == [0; 4],
        "restricted probe connected, a fixture listener accepted, or the reading was incomplete",
    )
}

struct Endpoints {
    listeners: [TcpListener; 4],
    ports: Ports,
}

impl Endpoints {
    fn bind() -> io::Result<Self> {
        let listeners = [
            exclusive_loopback(false)?,
            exclusive_loopback(true)?,
            exclusive_loopback(false)?,
            exclusive_loopback(false)?,
        ];
        let mut ports = [0; 4];
        for (port, listener) in ports.iter_mut().zip(&listeners) {
            *port = listener.local_addr()?.port();
        }
        require(
            ports
                .iter()
                .enumerate()
                .all(|(index, port)| *port != 0 && !ports[..index].contains(port)),
            "listener ports overlap",
        )?;
        let [v4, v6, proxy, origin] = ports;
        writeln!(io::stdout().lock(), "exclusive_listeners=true ipv4=127.0.0.1:{v4} ipv6=[::1]:{v6} proxy=127.0.0.1:{proxy} proxy_origin=127.0.0.1:{origin}")?;
        Ok(Self { listeners, ports })
    }

    fn observe(
        &self,
        phase: &str,
        identity: u32,
        probe: impl FnOnce(&[u8]) -> io::Result<(u32, Observation)>,
    ) -> io::Result<([[i32; 2]; 3], [u32; 4])> {
        let input: Vec<_> = self.ports.into_iter().flat_map(u16::to_le_bytes).collect();
        let stop = AtomicBool::new(false);
        let mut accepts = [0; 4];
        let (result, server) = thread::scope(|scope| {
            let server = scope.spawn(|| self.serve(&stop, &mut accepts));
            let result = probe(&input);
            stop.store(true, Ordering::Release);
            let accepts = server
                .join()
                .map_err(|_| io::Error::other("listener thread panicked"));
            (result, accepts.and_then(|value| value))
        });
        writeln!(
            io::stdout().lock(),
            "phase={phase} accepts_ipv4={} accepts_ipv6={} accepts_proxy={} accepts_origin={} counts_complete={}",
            accepts[0],
            accepts[1],
            accepts[2],
            accepts[3],
            server.is_ok()
        )?;
        let (pid, (token, reading)) = result?;
        for (case, [connect, exchange]) in CASES.into_iter().zip(reading) {
            writeln!(io::stdout().lock(), "phase={phase} pid={pid} process_exit=0 appcontainer={token} case={case} connect={connect} exchange={exchange}")?;
        }
        server?;
        require(token == identity, "unexpected probe token")?;
        Ok((reading, accepts))
    }

    fn serve(&self, stop: &AtomicBool, accepts: &mut [u32; 4]) -> io::Result<()> {
        let [v4, v6, proxy, origin] = &self.listeners;
        let deadline = Instant::now() + Duration::from_secs(20);
        // Drain the owned accept queues once more after the probe exits.
        while Instant::now() < deadline {
            let stopping = stop.load(Ordering::Acquire);
            for (listener, count) in [v4, v6].into_iter().zip(accepts.iter_mut()) {
                if let Some(mut stream) = accept(listener, count)? {
                    stream.write_all(MARKER)?;
                }
            }
            if let Some(mut client) = accept(proxy, &mut accepts[2])? {
                let request = connect_request(self.ports[3]);
                let mut received = vec![0; request.len()];
                client.read_exact(&mut received)?;
                require(
                    received == request.as_bytes(),
                    "unexpected synthetic CONNECT request",
                )?;
                // The only upstream is this fixture's own origin. No tunnel is exposed.
                let mut upstream = TcpStream::connect_timeout(&origin.local_addr()?, IO_TIMEOUT)?;
                upstream.set_read_timeout(Some(IO_TIMEOUT))?;
                let mut server = accept(origin, &mut accepts[3])?
                    .ok_or_else(|| io::Error::other("missing proxy origin connection"))?;
                require(
                    server.peer_addr()? == upstream.local_addr()?,
                    "unexpected proxy origin peer",
                )?;
                server.write_all(MARKER)?;
                let mut marker = [0; MARKER.len()];
                upstream.read_exact(&mut marker)?;
                require(&marker == MARKER, "unexpected proxy origin marker")?;
                client.write_all(CONNECT_OK)?;
                client.write_all(&marker)?;
            }
            require(
                accept(origin, &mut accepts[3])?.is_none(),
                "unexpected direct arrival at proxy origin",
            )?;
            if stopping {
                return Ok(());
            }
            thread::sleep(Duration::from_millis(5));
        }
        Err(io::Error::new(
            io::ErrorKind::TimedOut,
            "fixture listeners exceeded phase deadline",
        ))
    }
}

fn accept(listener: &TcpListener, count: &mut u32) -> io::Result<Option<TcpStream>> {
    match listener.accept() {
        Ok((stream, peer)) => {
            *count += 1;
            require(
                *count == 1 && peer.ip().is_loopback(),
                "unexpected connection count or peer",
            )?;
            stream.set_nonblocking(false)?;
            stream.set_read_timeout(Some(IO_TIMEOUT))?;
            stream.set_write_timeout(Some(IO_TIMEOUT))?;
            Ok(Some(stream))
        }
        Err(error) if error.kind() == io::ErrorKind::WouldBlock => Ok(None),
        Err(error) => Err(error),
    }
}

fn ordinary(image: &Path, work: &Path, input: &[u8]) -> io::Result<(u32, Observation)> {
    let mut child = Command::new(image)
        .creation_flags(CREATE_NO_WINDOW)
        .current_dir(work)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let pid = child.id();
    let sent = send_ports(child.stdin.take(), input);
    // SAFETY: The handle belongs to the ordinary child created here.
    let wait = unsafe { WaitForSingleObject(child.as_raw_handle(), 10_000) };
    if wait != WAIT_OBJECT_0 {
        let error = if wait == WAIT_TIMEOUT {
            io::Error::new(io::ErrorKind::TimedOut, "ordinary network probe timed out")
        } else {
            io::Error::last_os_error()
        };
        let _ = child.kill();
        child.wait()?;
        return Err(error);
    }
    let output = child.wait_with_output()?;
    require(
        output.status.success() && output.stderr.is_empty(),
        format!("ordinary probe pid={pid} failed: {}", output.status),
    )?;
    sent?;
    parse(pid, &output.stdout)
}

fn restricted_probe(
    grants @ [_, _, probe_dir, _, work]: [&Path; 5],
    digest: [u8; 32],
    input: &[u8],
) -> io::Result<(u32, Observation)> {
    let profile = Profile::create()?;
    let sid = profile.sid_string()?;
    let folder = profile_folder(&sid)?;
    require(folder.try_exists()?, "network profile folder missing")?;
    let grant = format!("*{sid}");
    let outcome = (|| {
        for path in grants {
            acl(path, &["/grant:r", &format!("{grant}:(RX)")])?;
            require(
                acl(path, &[])?.contains(&format!("{sid}:(RX)")),
                "network probe RX ACL missing",
            )?;
        }
        let mut child = launch(profile, probe_dir, digest, work)?;
        let pid = child.id();
        let sent = send_ports(child.stdin.take(), input);
        let code = match child.wait() {
            Ok(code) => code,
            Err(error) => {
                let cancelled = child.cancel()?;
                return Err(io::Error::other(format!(
                    "restricted wait failed: {error}; cancelled exit={cancelled}"
                )));
            }
        };
        writeln!(io::stdout().lock(), "restricted_pid={pid} restricted_exit={code} launcher_verified_pre_resume_job_token_image=true")?;
        require(code == 0, "restricted network probe process failed")?;
        sent?;
        let mut output = Vec::new();
        (&mut child.stdout).take(129).read_to_end(&mut output)?;
        require(output.len() < 129, "restricted probe output exceeds limit")?;
        expect_eof(&child.stdout)?;
        expect_eof(&child.stderr)?;
        parse(pid, &output)
    })();
    let removed = grants.map(|path| acl(path, &["/remove:g", &grant]));
    require(
        !folder.try_exists()?,
        "network AppContainer profile folder remains",
    )?;
    for result in removed {
        result?;
    }
    for path in grants {
        require(
            !acl(path, &[])?.contains(&sid),
            "network profile ACL remains",
        )?;
    }
    writeln!(
        io::stdout().lock(),
        "network_profile_folder_absent=true network_profile_acl_removed=true"
    )?;
    outcome
}

fn send_ports(pipe: Option<impl Write>, input: &[u8]) -> io::Result<()> {
    pipe.ok_or_else(|| io::Error::other("network probe stdin missing"))?
        .write_all(input)
}

fn parse(pid: u32, output: &[u8]) -> io::Result<(u32, Observation)> {
    require(output.len() < 129, "network probe output exceeds limit")?;
    let result = serde_json::from_slice(output)
        .map_err(|_| io::Error::other("invalid network probe output"))?;
    Ok((pid, result))
}

#[cfg(test)]
mod tests {
    use super::{check_positive, check_restricted, WSAEACCES};

    #[test]
    fn accepts_bounded_timeouts_without_native_denials() {
        assert!(check_restricted([[-3, -2]; 3], [0; 4]).is_ok());
        assert!(check_restricted([[WSAEACCES, -2]; 3], [0; 4]).is_ok());
    }

    #[test]
    fn rejects_any_restricted_connection_or_accept() {
        for case in 0..3 {
            let mut reading = [[-3, -2]; 3];
            reading[case] = [0, -3];
            assert!(check_restricted(reading, [0; 4]).is_err());
        }
        for endpoint in 0..4 {
            let mut accepts = [0; 4];
            accepts[endpoint] = 1;
            assert!(check_restricted([[-3, -2]; 3], accepts).is_err());
        }
        assert!(check_restricted([[-3, 0]; 3], [0; 4]).is_err());
    }

    #[test]
    fn requires_complete_positive_controls() {
        assert!(check_positive([[0, 0]; 3], [1; 4], "positive").is_ok());
        assert!(check_positive([[0, -3]; 3], [1; 4], "positive").is_err());
        assert!(check_positive([[0, 0]; 3], [1, 1, 1, 0], "positive").is_err());
    }
}
