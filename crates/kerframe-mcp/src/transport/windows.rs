use super::{McpServerHandle, McpServerStatus, Server, ipc, listen};
use interprocess::{
    local_socket::{GenericNamespaced, ListenerOptions, tokio::prelude::*},
    os::windows::{local_socket::ListenerOptionsExt, security_descriptor::SecurityDescriptor},
};
use std::{io, sync::Arc};
use win_security_identifier::prelude::*;

pub(super) fn bind(server: Server) -> io::Result<(McpServerHandle, McpServerStatus)> {
    let sid = SecurityIdentifier::get_current_user_sid().map_err(io::Error::other)?;
    let acl = widestring::U16CString::from_str(format!("D:P(D;;GA;;;NU)(A;;GRGW;;;{sid})"))
        .map_err(io::Error::other)?;
    let name = format!("kerframe-mcp-{}", std::process::id());

    let listener = Arc::new(
        ListenerOptions::new()
            .name(name.as_str().to_ns_name::<GenericNamespaced>()?)
            .security_descriptor(SecurityDescriptor::deserialize(&acl)?)
            .create_tokio()?,
    );

    let status = McpServerStatus {
        endpoint: format!(r"\\.\pipe\{name}"),
        bearer_token: None,
    };

    Ok(listen(
        status,
        Default::default(),
        move || {
            let listener = Arc::clone(&listener);
            async move { listener.accept().await }
        },
        move |stream, stop| ipc(stream, server.clone(), stop),
    ))
}
