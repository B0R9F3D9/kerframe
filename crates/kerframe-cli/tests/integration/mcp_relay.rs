#![cfg(unix)]

use std::{
    io::{Read, Write},
    os::unix::net::UnixListener,
    process::{Command, Stdio},
};

#[test]
#[expect(
    clippy::disallowed_methods,
    reason = "Exercise the real stdio relay including process shutdown"
)]
fn stdin_eof_drains_the_initialize_response() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("mcp.sock");

    let listener = UnixListener::bind(&path)?;
    let mut child = Command::new(env!("CARGO_BIN_EXE_kerframe"))
        .arg("--mcp-connect")
        .arg(path)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()?;

    let request = serde_json::json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "initialize",
        "params": {
            "protocolVersion": "2025-11-25",
            "capabilities": {},
            "clientInfo": {
                "name": "test",
                "version": "1"
            }
        }
    });

    writeln!(
        child.stdin.take().ok_or_else(|| anyhow::anyhow!("stdin"))?,
        "{request}"
    )?;

    let (mut peer, _) = listener.accept()?;
    let mut received = String::new();
    peer.read_to_string(&mut received)?;

    assert_eq!(received, format!("{request}\n"));
    let reply = serde_json::json!({
        "jsonrpc": "2.0",
        "id": 1,
        "result": {
            "protocolVersion": "2025-11-25",
            "capabilities": {},
            "serverInfo": {
                "name": "kerframe",
                "version": "1"
            }
        }
    });

    writeln!(peer, "{reply}")?;
    drop(peer);
    let output = child.wait_with_output()?;

    assert!(output.status.success());
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&output.stdout)?,
        reply
    );

    Ok(())
}
