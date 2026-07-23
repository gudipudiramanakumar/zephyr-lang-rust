// Copyright (c) 2026
// SPDX-License-Identifier: Apache-2.0

//! Blocking [`bt_hci`] transport support over Zephyr's HCI RAW channel.
//!
//! HCI RAW mode transfers ownership of the selected controller from Zephyr's
//! Bluetooth host to the caller. It cannot be used with [`super::Bluetooth`].

use core::cell::UnsafeCell;
use core::ffi::c_void;
use core::fmt;
use core::mem::MaybeUninit;
use core::ptr;

use bt_hci::controller::blocking::TryError;
#[cfg(feature = "bt-hci-async")]
use bt_hci::cmd::controller_baseband::Reset;
use bt_hci::transport::blocking::Transport;
use bt_hci::{ControllerToHostPacket, FromHciBytes, HostToControllerPacket, PacketKind};
use embedded_io::{ErrorKind, ErrorType};

#[cfg(feature = "bt-hci-async")]
use embassy_sync_08::{
    blocking_mutex::raw::CriticalSectionRawMutex,
    channel::{Channel, TrySendError},
};
#[cfg(feature = "bt-hci-async")]
use embassy_futures::yield_now;

use crate::raw;
use crate::sync::atomic::{AtomicBool, Ordering};
use crate::sys::{K_FOREVER, K_NO_WAIT};

/// Maximum H:4 packet size supported by the initial transport implementation.
pub const MAX_PACKET_SIZE: usize = 258;

/// Errors returned by [`HciRawTransport`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Error {
    /// Zephyr rejected a RAW channel, queue, or controller operation.
    Zephyr(u32),
    /// The HCI RAW channel has already been enabled.
    AlreadyEnabled,
    /// The caller buffer cannot hold the complete H:4 packet.
    BufferTooSmall,
    /// The packet kind is not supported by this transport configuration.
    UnsupportedPacket(PacketKind),
    /// The bt-hci packet could not be decoded.
    Decode(bt_hci::FromHciBytesError),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{self:?}")
    }
}

impl core::error::Error for Error {}

impl From<bt_hci::FromHciBytesError> for Error {
    fn from(error: bt_hci::FromHciBytesError) -> Self {
        Self::Decode(error)
    }
}

impl embedded_io::Error for Error {
    fn kind(&self) -> ErrorKind {
        match self {
            Self::Zephyr(_) => ErrorKind::Other,
            Self::AlreadyEnabled => ErrorKind::AlreadyExists,
            Self::BufferTooSmall => ErrorKind::OutOfMemory,
            Self::UnsupportedPacket(_) | Self::Decode(_) => ErrorKind::InvalidInput,
        }
    }
}

struct RawFifo {
    inner: UnsafeCell<MaybeUninit<raw::k_fifo>>,
}

impl RawFifo {
    const fn new() -> Self {
        Self {
            inner: UnsafeCell::new(MaybeUninit::uninit()),
        }
    }

    unsafe fn init(&self) -> *mut raw::k_fifo {
        let fifo = (*self.inner.get()).as_mut_ptr();
        ptr::write(fifo, core::mem::zeroed());
        raw::zr_hci_raw_fifo_init(fifo);
        fifo
    }

    unsafe fn get(&self) -> *mut raw::k_fifo {
        (*self.inner.get()).as_mut_ptr()
    }
}

// SAFETY: the FIFO is initialized once before its address is passed to Zephyr,
// then accessed through Zephyr's synchronized FIFO API.
unsafe impl Sync for RawFifo {}

static RAW_FIFO: RawFifo = RawFifo::new();
static RAW_ENABLED: AtomicBool = AtomicBool::new(false);
static TRANSPORT: HciRawTransport = HciRawTransport { _private: () };

#[cfg(feature = "bt-hci-async")]
static RX_PACKETS: Channel<CriticalSectionRawMutex, RawPacket, 8> = Channel::new();

#[cfg(feature = "bt-hci-async")]
#[derive(Clone, Copy)]
struct RawPacket {
    bytes: [u8; MAX_PACKET_SIZE],
    len: usize,
}

/// Process-wide blocking transport over Zephyr's HCI RAW channel.
pub struct HciRawTransport {
    _private: (),
}

impl HciRawTransport {
    /// Enable Zephyr HCI RAW mode and return its process-wide transport.
    ///
    /// This may be called exactly once. The returned transport is valid for
    /// the rest of the application lifetime.
    pub fn enable() -> Result<&'static Self, Error> {
        if RAW_ENABLED.swap(true, Ordering::AcqRel) {
            return Err(Error::AlreadyEnabled);
        }

        // SAFETY: RAW_FIFO has static storage and is initialized before its
        // pointer is retained by Zephyr.
        let fifo = unsafe { RAW_FIFO.init() };
        let result = unsafe { raw::bt_enable_raw(fifo) };
        if result < 0 {
            RAW_ENABLED.store(false, Ordering::Release);
            return Err(Error::Zephyr((-result) as u32));
        }

        Ok(&TRANSPORT)
    }

    /// Attempt to receive one controller packet without blocking.
    pub fn try_read<'a>(
        &self,
        rx: &'a mut [u8],
    ) -> Result<Option<ControllerToHostPacket<'a>>, Error> {
        match self.recv(rx, K_NO_WAIT) {
            Err(Error::Zephyr(code)) if code == raw::EAGAIN => Ok(None),
            result => result.map(Some),
        }
    }

    /// Forward controller packets from Zephyr's RAW FIFO into the async
    /// transport queue. Run this for the application's lifetime on an
    /// Embassy task when using the `bt-hci-async` feature.
    #[cfg(feature = "bt-hci-async")]
    pub async fn run_rx(&'static self) -> ! {
        crate::printkln!("rust hci-raw: async RX forwarder started");
        loop {
            let mut packet = RawPacket {
                bytes: [0; MAX_PACKET_SIZE],
                len: 0,
            };

            match self.recv_bytes(&mut packet.bytes, K_NO_WAIT) {
                Ok(len) => {
                    packet.len = len;
                    crate::printkln!("rust hci-raw: queued controller packet ({} bytes)", len);
                    RX_PACKETS.send(packet).await;
                }
                Err(Error::Zephyr(code)) if code == raw::EAGAIN => {
                    yield_now().await;
                }
                Err(_) => yield_now().await,
            }
        }
    }

    /// Block on Zephyr's RAW FIFO and forward packets to the async transport
    /// queue. Run this on a dedicated Zephyr thread when the controller's
    /// lower-layer work must remain schedulable while Rust runs an executor.
    #[cfg(feature = "bt-hci-async")]
    pub fn run_rx_blocking(&'static self) -> ! {
        crate::printkln!("rust hci-raw: blocking RX forwarder started");
        loop {
            let mut packet = RawPacket {
                bytes: [0; MAX_PACKET_SIZE],
                len: 0,
            };
            match self.recv_bytes(&mut packet.bytes, K_FOREVER) {
                Ok(len) => {
                    packet.len = len;
                    crate::printkln!("rust hci-raw: queued controller packet ({} bytes)", len);
                    // Do not silently discard controller packets when the
                    // async host is briefly busy. Hold this packet and yield
                    // until the executor drains a channel slot.
                    loop {
                        match RX_PACKETS.try_send(packet) {
                            Ok(()) => break,
                            Err(TrySendError::Full(returned)) => {
                                packet = returned;
                                // SAFETY: this runs on a dedicated
                                // preemptible Zephyr thread.
                                unsafe { raw::k_yield() };
                            }
                        }
                    }
                }
                Err(error) => crate::printkln!("rust hci-raw: RX error: {:?}", error),
            }
        }
    }

    /// Run the enabled process-wide RAW receiver on a dedicated Zephyr thread.
    ///
    /// Call this only after [`Self::enable`].
    #[cfg(feature = "bt-hci-async")]
    pub fn run_enabled_rx_blocking() -> ! {
        TRANSPORT.run_rx_blocking()
    }

    /// Reset the physical controller before starting an external Rust host.
    ///
    /// Some controller transports require the reset response to be consumed
    /// synchronously during their startup window.
    #[cfg(feature = "bt-hci-async")]
    pub fn reset_for_external_host(&self) -> Result<(), Error> {
        match <Self as Transport>::write(self, &Reset::new()) {
            Ok(()) => {}
            Err(TryError::Busy) => return Err(Error::Zephyr(raw::EAGAIN)),
            Err(TryError::Error(error)) => return Err(error),
        }

        let mut response = [0u8; MAX_PACKET_SIZE];
        match <Self as Transport>::read(self, &mut response) {
            Ok(_) => Ok(()),
            Err(TryError::Busy) => Err(Error::Zephyr(raw::EAGAIN)),
            Err(TryError::Error(error)) => Err(error),
        }
    }

    /// Send the core event mask used by `trouble-host` and synchronously wait
    /// for its controller response.
    ///
    /// This is a startup diagnostic for controller integrations. It runs
    /// before the async RAW receiver owns the FIFO.
    #[cfg(feature = "bt-hci-async")]
    pub fn probe_set_event_mask(&self) -> Result<(), Error> {
        // HCI Set Event Mask (0x0c01), matching trouble-host's initial mask.
        const COMMAND: [u8; 11] = [
            0x01, 0x0c, 0x08, 0x9c, 0x80, 0x00, 0x00, 0x00, 0x80, 0x00, 0x20,
        ];

        self.send_command_bytes(&COMMAND)?;
        let mut response = [0u8; MAX_PACKET_SIZE];
        let response = self.recv(&mut response, K_FOREVER)?;
        crate::printkln!("rust hci-raw: Set Event Mask probe response: {:?}", response);
        Ok(())
    }

    /// Repeat the event-mask probe through the async receiver.
    ///
    /// This verifies that the dedicated Zephyr FIFO forwarder and Embassy
    /// channel can deliver a controller command completion before an external
    /// host takes control of the transport.
    #[cfg(feature = "bt-hci-async")]
    pub async fn probe_set_event_mask_async(&self) -> Result<(), Error> {
        const COMMAND: [u8; 11] = [
            0x01, 0x0c, 0x08, 0x9c, 0x80, 0x00, 0x00, 0x00, 0x80, 0x00, 0x20,
        ];

        self.send_command_bytes(&COMMAND)?;
        let mut response = [0u8; MAX_PACKET_SIZE];
        let response = <Self as bt_hci::transport::Transport>::read(self, &mut response).await?;
        crate::printkln!(
            "rust hci-raw: async Set Event Mask probe response: {:?}",
            response
        );
        Ok(())
    }

    fn recv<'a>(
        &self,
        rx: &'a mut [u8],
        timeout: raw::k_timeout_t,
    ) -> Result<ControllerToHostPacket<'a>, Error> {
        let len = self.recv_bytes(rx, timeout)?;
        ControllerToHostPacket::from_hci_bytes_complete(&rx[..len]).map_err(Error::Decode)
    }

    #[cfg(feature = "bt-hci-async")]
    fn send_command_bytes(&self, bytes: &[u8]) -> Result<(), Error> {
        let buffer = unsafe {
            raw::bt_buf_get_tx(
                raw::bt_buf_type_BT_BUF_CMD,
                K_NO_WAIT,
                bytes.as_ptr() as *const c_void,
                bytes.len(),
            )
        };
        if buffer.is_null() {
            return Err(Error::Zephyr(raw::ENOMEM));
        }

        let result = unsafe { raw::bt_send(buffer) };
        if result < 0 {
            unsafe { raw::net_buf_unref(buffer) };
            return Err(Error::Zephyr((-result) as u32));
        }
        Ok(())
    }

    fn recv_bytes(&self, rx: &mut [u8], timeout: raw::k_timeout_t) -> Result<usize, Error> {
        // SAFETY: the FIFO is initialized by enable() before this transport is
        // made available. The returned net_buf belongs to the caller until it
        // is released with net_buf_unref().
        let buffer =
            unsafe { raw::zr_hci_raw_fifo_get(RAW_FIFO.get(), timeout) as *mut raw::net_buf };
        if buffer.is_null() {
            return Err(Error::Zephyr(raw::EAGAIN));
        }

        // SAFETY: Zephyr provides a valid net_buf with `len` bytes at `data`.
        let data = unsafe {
            let simple = (*buffer).__bindgen_anon_2.b.as_ref();
            core::slice::from_raw_parts(simple.data, usize::from(simple.len))
        };
        if data.len() > rx.len() {
            unsafe { raw::net_buf_unref(buffer) };
            return Err(Error::BufferTooSmall);
        }

        rx[..data.len()].copy_from_slice(data);
        unsafe { raw::net_buf_unref(buffer) };
        Ok(data.len())
    }
}

impl ErrorType for HciRawTransport {
    type Error = Error;
}

impl Transport for HciRawTransport {
    fn read<'a>(
        &self,
        rx: &'a mut [u8],
    ) -> Result<ControllerToHostPacket<'a>, TryError<Self::Error>> {
        self.recv(rx, K_FOREVER).map_err(TryError::Error)
    }

    fn write<T: HostToControllerPacket>(&self, value: &T) -> Result<(), TryError<Self::Error>> {
        let kind = value_kind(T::KIND)?;
        if value.size() > MAX_PACKET_SIZE - 1 {
            return Err(TryError::Error(Error::BufferTooSmall));
        }

        let mut payload = [0u8; MAX_PACKET_SIZE - 1];
        let mut writer = SliceWriter::new(&mut payload);
        value.write_hci(&mut writer).map_err(TryError::Error)?;
        let payload_len = writer.len();
        drop(writer);

        if payload_len >= 3 && matches!(T::KIND, PacketKind::Cmd) {
            crate::printkln!(
                "rust hci-raw: command bytes {:02x} {:02x} {:02x}",
                payload[0],
                payload[1],
                payload[2]
            );
        }
        if payload_len == 11 && matches!(T::KIND, PacketKind::Cmd) {
            crate::printkln!(
                "rust hci-raw: command parameters {:02x} {:02x} {:02x} {:02x} {:02x} {:02x} {:02x} {:02x}",
                payload[3],
                payload[4],
                payload[5],
                payload[6],
                payload[7],
                payload[8],
                payload[9],
                payload[10]
            );
        }

        // SAFETY: the HCI RAW subsystem owns the configured TX buffer pools.
        // bt_send() consumes the buffer on success; the error path below frees it.
        let buffer = unsafe {
            raw::bt_buf_get_tx(
                kind,
                K_NO_WAIT,
                payload.as_ptr() as *const c_void,
                payload_len,
            )
        };
        if buffer.is_null() {
            return Err(TryError::Error(Error::Zephyr(raw::ENOMEM)));
        }

        let result = unsafe { raw::bt_send(buffer) };
        if result < 0 {
            unsafe { raw::net_buf_unref(buffer) };
            return Err(TryError::Error(Error::Zephyr((-result) as u32)));
        }

        crate::printkln!("rust hci-raw: bt_send completed");

        Ok(())
    }
}

#[cfg(feature = "bt-hci-async")]
impl bt_hci::transport::Transport for HciRawTransport {
    async fn read<'a>(&self, rx: &'a mut [u8]) -> Result<ControllerToHostPacket<'a>, Self::Error> {
        let packet = RX_PACKETS.receive().await;
        if packet.len > rx.len() {
            return Err(Error::BufferTooSmall);
        }
        rx[..packet.len].copy_from_slice(&packet.bytes[..packet.len]);
        ControllerToHostPacket::from_hci_bytes_complete(&rx[..packet.len]).map_err(Error::Decode)
    }

    async fn write<T: HostToControllerPacket>(&self, value: &T) -> Result<(), Self::Error> {
        crate::printkln!("rust hci-raw: sending {:?} packet ({} bytes)", T::KIND, value.size());
        <Self as Transport>::write(self, value).map_err(|error| match error {
            TryError::Busy => Error::Zephyr(raw::EAGAIN),
            TryError::Error(error) => error,
        })
    }
}

#[cfg(feature = "bt-hci-async")]
impl ErrorType for &HciRawTransport {
    type Error = Error;
}

#[cfg(feature = "bt-hci-async")]
impl bt_hci::transport::Transport for &HciRawTransport {
    async fn read<'a>(&self, rx: &'a mut [u8]) -> Result<ControllerToHostPacket<'a>, Self::Error> {
        <HciRawTransport as bt_hci::transport::Transport>::read(*self, rx).await
    }

    async fn write<T: HostToControllerPacket>(&self, value: &T) -> Result<(), Self::Error> {
        <HciRawTransport as bt_hci::transport::Transport>::write(*self, value).await
    }
}

fn value_kind(kind: PacketKind) -> Result<raw::bt_buf_type, TryError<Error>> {
    match kind {
        PacketKind::Cmd => Ok(raw::bt_buf_type_BT_BUF_CMD),
        PacketKind::AclData => Ok(raw::bt_buf_type_BT_BUF_ACL_OUT),
        unsupported => Err(TryError::Error(Error::UnsupportedPacket(unsupported))),
    }
}

struct SliceWriter<'a> {
    buffer: &'a mut [u8],
    len: usize,
}

impl<'a> SliceWriter<'a> {
    fn new(buffer: &'a mut [u8]) -> Self {
        Self { buffer, len: 0 }
    }

    fn len(&self) -> usize {
        self.len
    }
}

impl ErrorType for SliceWriter<'_> {
    type Error = Error;
}

impl embedded_io::Write for SliceWriter<'_> {
    fn write(&mut self, bytes: &[u8]) -> Result<usize, Self::Error> {
        let remaining = self.buffer.len().saturating_sub(self.len);
        if bytes.len() > remaining {
            return Err(Error::BufferTooSmall);
        }
        self.buffer[self.len..self.len + bytes.len()].copy_from_slice(bytes);
        self.len += bytes.len();
        Ok(bytes.len())
    }

    fn flush(&mut self) -> Result<(), Self::Error> {
        Ok(())
    }
}
