use super::ipc::{ControlRequest, Status, endpoint, read_line, read_token, write_all_nonblocking};
use std::{io, path::Path, time::Duration};

pub(super) fn request(dir: &Path, stop: bool) -> io::Result<Status> {
    let mut stream = match interprocess::local_socket::ConnectOptions::new()
        .name(endpoint(dir)?)
        .wait_mode(interprocess::ConnectWaitMode::Timeout(Duration::from_secs(
            1,
        )))
        .nonblocking_stream(true)
        .connect_sync()
    {
        Ok(s) => s,
        Err(e)
            if matches!(
                e.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused
            ) =>
        {
            return Ok(Status::stopped());
        }
        Err(e) => return Err(e),
    };
    let request = ControlRequest {
        command: if stop { "stop" } else { "status" }.into(),
        token: read_token(dir)?,
    };
    let mut line = serde_json::to_vec(&request)?;
    line.push(b'\n');
    write_all_nonblocking(&mut stream, &line)?;
    Ok(serde_json::from_slice(&read_line::<16384>(&mut stream)?)?)
}
