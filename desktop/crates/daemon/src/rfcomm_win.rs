//! Bluetooth classic RFCOMM acceptor (Windows only, behind the `rfcomm` cargo feature).
//!
//! Ported from the idea in Portal-Windows `BluetoothUnlockService.cs` (GPL-3.0, see
//! NOTICE-PORTAL.md): advertise an RFCOMM service with WinRT, accept the watch's connection
//! (OS-level encrypted + authenticated pairing required) and keep it as the live link.
//! Unlike Portal, the link carries WristKey's signed challenge/response frames, so the
//! Bluetooth address is only a label -- trust comes from the ECDSA signature.
//!
//! NOT built or run by the author (no Windows toolchain): expect compile fixes.

use std::sync::Arc;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tracing::{info, warn};
use windows_rfcomm::core::GUID;
use windows_rfcomm::Devices::Bluetooth::Rfcomm::{RfcommServiceId, RfcommServiceProvider};
use windows_rfcomm::Foundation::TypedEventHandler;
use windows_rfcomm::Networking::Sockets::{
    SocketProtectionLevel, StreamSocketListener, StreamSocketListenerConnectionReceivedEventArgs,
};
use windows_rfcomm::Storage::Streams::{DataReader, DataWriter, InputStreamOptions};
use wristkey_net::{Conn, LinkHub};

pub async fn start(hub: Arc<LinkHub>) -> windows_rfcomm::core::Result<()> {
    let uuid = wristkey_core::transport::RFCOMM_SERVICE_UUID.replace('-', "");
    let guid = GUID::from_u128(u128::from_str_radix(&uuid, 16).expect("valid uuid"));
    let provider = RfcommServiceProvider::CreateAsync(&RfcommServiceId::FromUuid(guid)?)?.get()?;
    let listener = StreamSocketListener::new()?;
    let handle = tokio::runtime::Handle::current();

    listener.ConnectionReceived(&TypedEventHandler::new(
        move |_, args: &Option<StreamSocketListenerConnectionReceivedEventArgs>| {
            let Some(args) = args else { return Ok(()) };
            let socket = args.Socket()?;
            let peer = socket
                .Information()
                .and_then(|i| i.RemoteAddress())
                .and_then(|h| h.DisplayName())
                .map(|s| s.to_string())
                .unwrap_or_else(|_| "bluetooth".into());
            info!("RFCOMM connection from {}", peer);

            let reader = DataReader::CreateDataReader(&socket.InputStream()?)?;
            reader.SetInputStreamOptions(InputStreamOptions::Partial)?;
            let writer = DataWriter::CreateDataWriter(&socket.OutputStream()?)?;

            // Bridge the WinRT streams to a tokio duplex so the shared framing/hub code runs unchanged.
            let (ours, bridge) = tokio::io::duplex(64 * 1024);
            let (mut bridge_rx, mut bridge_tx) = tokio::io::split(bridge);

            // socket -> hub
            let h = handle.clone();
            std::thread::spawn(move || {
                let _socket_alive = socket; // keep the socket open for the life of the link
                loop {
                    let n = match reader.LoadAsync(4096).and_then(|op| op.get()) {
                        Ok(n) if n > 0 => n as usize,
                        _ => break,
                    };
                    let mut buf = vec![0u8; n];
                    if reader.ReadBytes(&mut buf).is_err() { break; }
                    if h.block_on(bridge_tx.write_all(&buf)).is_err() { break; }
                }
                let _ = h.block_on(bridge_tx.shutdown());
            });
            // hub -> socket
            let h2 = handle.clone();
            std::thread::spawn(move || {
                let mut buf = vec![0u8; 4096];
                loop {
                    let n = match h2.block_on(bridge_rx.read(&mut buf)) { Ok(n) if n > 0 => n, _ => break };
                    if writer.WriteBytes(&buf[..n]).is_err() { break; }
                    if writer.StoreAsync().and_then(|op| op.get()).is_err() { break; }
                }
            });

            let hub = hub.clone();
            handle.spawn(async move { hub.offer(Conn::from_stream(ours, &peer).boxed()).await; });
            Ok(())
        },
    ))?;

    listener
        .BindServiceNameAsync(
            &provider.ServiceId()?.AsString()?,
            SocketProtectionLevel::BluetoothEncryptionWithAuthentication,
        )?
        .get()?;
    provider.StartAdvertising(&listener)?;
    info!("RFCOMM service advertised");
    // Keep provider + listener alive for the process lifetime.
    std::mem::forget(provider);
    std::mem::forget(listener);
    Ok(())
}
