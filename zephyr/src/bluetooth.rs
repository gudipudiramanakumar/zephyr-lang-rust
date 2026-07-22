// Copyright (c) 2026
// SPDX-License-Identifier: Apache-2.0

//! Minimal Bluetooth LE GAP support for Rust applications.
//!
//! This module currently wraps the most basic advertising path on top of the
//! raw `bt_*` bindings from `zephyr-sys`.

use core::{cell::UnsafeCell, mem::MaybeUninit};

use crate::sync::{
    atomic::{AtomicBool, Ordering},
    SpinMutex,
};
use crate::{error, raw, Result};

#[cfg(feature = "bt-hci")]
pub mod hci_raw;

// Bindgen does not currently surface these enum values as Rust constants, but
// `bt_le_adv_param.options` still expects the Zephyr bit layout from
// `include/zephyr/bluetooth/bluetooth.h`.
const BT_LE_ADV_OPT_CONN: u32 = (1 << 0) | (1 << 1);
const BT_LE_ADV_OPT_USE_IDENTITY: u32 = 1 << 2;

static CALLBACKS: SpinMutex<ConnectionCallbacks> = SpinMutex::new(ConnectionCallbacks::new());
static CALLBACKS_REGISTERED: AtomicBool = AtomicBool::new(false);
static RAW_CONN_CALLBACKS: RawConnectionCallbacks = RawConnectionCallbacks::new();

struct RawConnectionCallbacks {
    inner: UnsafeCell<MaybeUninit<raw::bt_conn_cb>>,
}

impl RawConnectionCallbacks {
    const fn new() -> Self {
        Self {
            inner: UnsafeCell::new(MaybeUninit::uninit()),
        }
    }

    unsafe fn write(&self, callbacks: raw::bt_conn_cb) -> *mut raw::bt_conn_cb {
        (*self.inner.get()).write(callbacks)
    }
}

// SAFETY: the contained callback struct is written exactly once during startup
// registration and then handed to Zephyr as stable static storage. Access is
// coordinated by `CALLBACKS_REGISTERED`, so this wrapper only provides the
// required `Sync` for a fixed-address process-lifetime object.
unsafe impl Sync for RawConnectionCallbacks {}

/// Handle to the Zephyr Bluetooth subsystem.
pub struct Bluetooth {
    _private: (),
}

impl Bluetooth {
    /// Enable the Bluetooth subsystem synchronously.
    pub fn enable() -> Result<Self> {
        error::to_result_void(unsafe { raw::bt_enable(None) })?;
        Ok(Self { _private: () })
    }

    /// Check whether the Bluetooth subsystem is ready.
    pub fn is_ready(&self) -> bool {
        unsafe { raw::bt_is_ready() }
    }

    /// Register global connection callbacks for the Zephyr Bluetooth host.
    ///
    /// These callbacks are process-wide, matching Zephyr's native callback
    /// registration model.
    pub fn set_connection_callbacks(&self, callbacks: ConnectionCallbacks) -> Result<()> {
        *CALLBACKS.lock().unwrap() = callbacks;

        if !CALLBACKS_REGISTERED.swap(true, Ordering::AcqRel) {
            let mut raw_callbacks: raw::bt_conn_cb = Default::default();
            raw_callbacks.connected = Some(connection_connected_trampoline);
            raw_callbacks.disconnected = Some(connection_disconnected_trampoline);

            // SAFETY: registration happens once, before the pointer is handed
            // to Zephyr, and the storage remains valid for the process
            // lifetime.
            let callback_ptr = unsafe { RAW_CONN_CALLBACKS.write(raw_callbacks) };

            // SAFETY: the callback struct has just been initialized above and
            // remains in static storage for the rest of the process lifetime.
            let result = unsafe { raw::bt_conn_cb_register(callback_ptr) };
            if let Err(err) = error::to_result_void(result) {
                CALLBACKS_REGISTERED.store(false, Ordering::Release);
                return Err(err);
            }
        }

        Ok(())
    }

    /// Start legacy advertising with the supplied advertising and scan-response data.
    pub fn start_advertising<const AD: usize, const SD: usize>(
        &self,
        params: &AdvertisingParameters,
        ad: &[Advertisement<'_>; AD],
        sd: &[Advertisement<'_>; SD],
    ) -> Result<()> {
        let raw_ad = ad.map(|item| item.as_raw());
        let raw_sd = sd.map(|item| item.as_raw());

        error::to_result_void(unsafe {
            raw::bt_le_adv_start(
                params.as_raw(),
                raw_ad.as_ptr(),
                raw_ad.len(),
                raw_sd.as_ptr(),
                raw_sd.len(),
            )
        })
    }

    /// Update the data used by an active advertiser.
    pub fn update_advertising_data<const AD: usize, const SD: usize>(
        &self,
        ad: &[Advertisement<'_>; AD],
        sd: &[Advertisement<'_>; SD],
    ) -> Result<()> {
        let raw_ad = ad.map(|item| item.as_raw());
        let raw_sd = sd.map(|item| item.as_raw());

        error::to_result_void(unsafe {
            raw::bt_le_adv_update_data(raw_ad.as_ptr(), raw_ad.len(), raw_sd.as_ptr(), raw_sd.len())
        })
    }

    /// Stop the active advertiser.
    pub fn stop_advertising(&self) -> Result<()> {
        error::to_result_void(unsafe { raw::bt_le_adv_stop() })
    }
}

/// Advertisement payload element.
#[derive(Clone, Copy)]
pub struct Advertisement<'a> {
    kind: u8,
    payload: &'a [u8],
}

impl<'a> Advertisement<'a> {
    /// Construct a raw advertising element.
    pub const fn new(kind: u8, payload: &'a [u8]) -> Self {
        Self { kind, payload }
    }

    /// Construct the Flags advertising element.
    pub const fn flags(flags: &'a [u8]) -> Self {
        Self::new(raw::BT_DATA_FLAGS as u8, flags)
    }

    /// Construct the Complete Local Name advertising element.
    pub const fn complete_name(name: &'a [u8]) -> Self {
        Self::new(raw::BT_DATA_NAME_COMPLETE as u8, name)
    }

    fn as_raw(self) -> raw::bt_data {
        raw::bt_data {
            type_: self.kind,
            data_len: self.payload.len() as u8,
            data: self.payload.as_ptr(),
        }
    }
}

/// Advertising parameter wrapper for legacy advertising.
pub struct AdvertisingParameters {
    raw: raw::bt_le_adv_param,
}

impl AdvertisingParameters {
    /// Construct advertising parameters from explicit Zephyr values.
    pub const fn new(options: u32, interval_min: u32, interval_max: u32) -> Self {
        Self {
            raw: raw::bt_le_adv_param {
                id: raw::BT_ID_DEFAULT as u8,
                sid: 0,
                secondary_max_skip: 0,
                tx_power: 0,
                options,
                interval_min,
                interval_max,
                peer: core::ptr::null(),
            },
        }
    }

    /// Connectable legacy advertising with Zephyr's fast interval preset 2.
    pub const fn connectable() -> Self {
        Self::new(
            BT_LE_ADV_OPT_CONN,
            raw::BT_GAP_ADV_FAST_INT_MIN_2,
            raw::BT_GAP_ADV_FAST_INT_MAX_2,
        )
    }

    /// Non-connectable identity advertising with Zephyr's fast interval preset 2.
    pub const fn non_connectable() -> Self {
        Self::new(
            BT_LE_ADV_OPT_USE_IDENTITY,
            raw::BT_GAP_ADV_FAST_INT_MIN_2,
            raw::BT_GAP_ADV_FAST_INT_MAX_2,
        )
    }

    /// Set an additional legacy advertising option bit.
    pub const fn with_option(mut self, option: u32) -> Self {
        self.raw.options |= option;
        self
    }

    fn as_raw(&self) -> &raw::bt_le_adv_param {
        &self.raw
    }
}

impl Default for AdvertisingParameters {
    fn default() -> Self {
        Self::connectable()
    }
}

/// Borrowed view of a Zephyr Bluetooth connection during a callback.
#[derive(Clone, Copy)]
pub struct Connection {
    raw: *mut raw::bt_conn,
}

impl Connection {
    /// Expose the raw Zephyr connection pointer for advanced FFI use.
    pub const fn as_raw(self) -> *mut raw::bt_conn {
        self.raw
    }
}

/// Function pointer invoked when a connection is established.
pub type ConnectedCallback = fn(Connection, u8);

/// Function pointer invoked when a connection is disconnected.
pub type DisconnectedCallback = fn(Connection, u8);

/// Global Bluetooth connection callbacks.
#[derive(Clone, Copy)]
pub struct ConnectionCallbacks {
    connected: Option<ConnectedCallback>,
    disconnected: Option<DisconnectedCallback>,
}

impl ConnectionCallbacks {
    /// Construct an empty callback set.
    pub const fn new() -> Self {
        Self {
            connected: None,
            disconnected: None,
        }
    }

    /// Set the callback invoked after a connection is established.
    pub const fn with_connected(mut self, callback: ConnectedCallback) -> Self {
        self.connected = Some(callback);
        self
    }

    /// Set the callback invoked after a connection is disconnected.
    pub const fn with_disconnected(mut self, callback: DisconnectedCallback) -> Self {
        self.disconnected = Some(callback);
        self
    }
}

unsafe extern "C" fn connection_connected_trampoline(conn: *mut raw::bt_conn, err: u8) {
    if let Some(callback) = CALLBACKS.lock().unwrap().connected {
        callback(Connection { raw: conn }, err);
    }
}

unsafe extern "C" fn connection_disconnected_trampoline(conn: *mut raw::bt_conn, reason: u8) {
    if let Some(callback) = CALLBACKS.lock().unwrap().disconnected {
        callback(Connection { raw: conn }, reason);
    }
}
