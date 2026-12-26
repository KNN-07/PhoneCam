use std::net::{SocketAddr, ToSocketAddrs};

use phonecam_protocol::Handshake;
use tokio::net::TcpListener;

use crate::{TransportConnection, TransportError};

pub struct PhoneCamServer {
    listener: TcpListener,
    local_handshake: Handshake,
}

impl PhoneCamServer {
    pub async fn bind<A: ToSocketAddrs>(
        addr: A,
        local_handshake: Handshake,
    ) -> Result<Self, TransportError> {
        local_handshake.validate()?;
        let addrs: Vec<_> = addr.to_socket_addrs()?.collect();
        let listener = TcpListener::bind(addrs.as_slice()).await?;
        Ok(Self {
            listener,
            local_handshake,
        })
    }

    pub fn local_addr(&self) -> Result<SocketAddr, TransportError> {
        Ok(self.listener.local_addr()?)
    }

    pub async fn accept(&self) -> Result<TransportConnection, TransportError> {
        let (stream, _) = self.listener.accept().await?;
        stream.set_nodelay(true)?;

        TransportConnection::from_stream(stream, self.local_handshake.clone()).await
    }
}
