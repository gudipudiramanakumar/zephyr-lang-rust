// Copyright (c) 2026
// SPDX-License-Identifier: Apache-2.0

#![no_std]

use core::{cmp, str};
use core::cell::UnsafeCell;
use core::ffi::c_void;
use core::mem::MaybeUninit;
use core::ptr::{addr_of, addr_of_mut};

use log::info;
use zephyr::bluetooth::{
    Advertisement, AdvertisingParameters, Bluetooth, Connection, ConnectionCallbacks,
};
use zephyr::raw;
use zephyr::sync::SpinMutex;
use zephyr::{error, Result};

const FLAGS: [u8; 1] = [(zephyr::raw::BT_LE_AD_GENERAL | zephyr::raw::BT_LE_AD_NO_BREDR) as u8];
const GATT_VALUE_MAX: usize = 32;
const GATT_PERM_READ: u16 = 1 << 0;
const GATT_PERM_WRITE: u16 = 1 << 1;

struct GattValue {
    len: usize,
    bytes: [u8; GATT_VALUE_MAX],
}

static GATT_VALUE: SpinMutex<GattValue> = SpinMutex::new(GattValue {
    len: 15,
    bytes: *b"hello from rust\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0",
});

struct GattState {
    gatt_primary_uuid: raw::bt_uuid_16,
    gatt_chrc_uuid: raw::bt_uuid_16,
    service_uuid: raw::bt_uuid_128,
    value_uuid: raw::bt_uuid_128,
    service_val: raw::bt_gatt_service_val,
    characteristic: raw::bt_gatt_chrc,
    attrs: [raw::bt_gatt_attr; 3],
    service: raw::bt_gatt_service,
}

struct StaticGattState {
    inner: UnsafeCell<MaybeUninit<GattState>>,
}

impl StaticGattState {
    const fn new() -> Self {
        Self {
            inner: UnsafeCell::new(MaybeUninit::uninit()),
        }
    }

    unsafe fn init(&self) -> *mut GattState {
        let state = (*self.inner.get()).as_mut_ptr();
        init_gatt_state(state);
        state
    }
}

// SAFETY: the GATT state is written once during startup and then kept in fixed
// process-lifetime storage after registration with Zephyr.
unsafe impl Sync for StaticGattState {}

static GATT_STATE: StaticGattState = StaticGattState::new();

fn build_uuid16(value: u16) -> raw::bt_uuid_16 {
    raw::bt_uuid_16 {
        uuid: raw::bt_uuid {
            type_: raw::BT_UUID_TYPE_16 as u8,
        },
        val: value,
    }
}

fn build_uuid128(value: [u8; 16]) -> raw::bt_uuid_128 {
    raw::bt_uuid_128 {
        uuid: raw::bt_uuid {
            type_: raw::BT_UUID_TYPE_128 as u8,
        },
        val: value,
    }
}

fn build_attr(
    uuid: *const raw::bt_uuid,
    read: raw::bt_gatt_attr_read_func_t,
    write: raw::bt_gatt_attr_write_func_t,
    user_data: *mut c_void,
    perm: u16,
) -> raw::bt_gatt_attr {
    let mut attr = raw::bt_gatt_attr {
        uuid,
        read,
        write,
        user_data,
        ..Default::default()
    };
    attr.set_perm(perm);
    attr.set__auto_assigned_handle(false);
    attr
}

unsafe fn init_gatt_state(state: *mut GattState) {
    state.write(GattState {
        gatt_primary_uuid: build_uuid16(raw::BT_UUID_GATT_PRIMARY_VAL as u16),
        gatt_chrc_uuid: build_uuid16(raw::BT_UUID_GATT_CHRC_VAL as u16),
        service_uuid: build_uuid128([
            0xef, 0xcd, 0xab, 0x89, 0x67, 0x45, 0x23, 0x81, 0xef, 0x4d, 0xbc, 0x9a, 0x78, 0x56,
            0x34, 0x12,
        ]),
        value_uuid: build_uuid128([
            0xef, 0xcd, 0xab, 0x89, 0x67, 0x45, 0x23, 0x81, 0xef, 0x4d, 0xbc, 0x9a, 0x79, 0x56,
            0x34, 0x12,
        ]),
        service_val: raw::bt_gatt_service_val {
            uuid: core::ptr::null(),
            end_handle: 0,
        },
        characteristic: raw::bt_gatt_chrc {
            uuid: core::ptr::null(),
            value_handle: 0,
            properties: (raw::BT_GATT_CHRC_READ | raw::BT_GATT_CHRC_WRITE) as u8,
        },
        attrs: Default::default(),
        service: Default::default(),
    });

    (*state).service_val.uuid = addr_of!((*state).service_uuid.uuid);
    (*state).characteristic.uuid = addr_of!((*state).value_uuid.uuid);
    (*state).attrs = [
        build_attr(
            addr_of!((*state).gatt_primary_uuid.uuid),
            Some(raw::bt_gatt_attr_read_service),
            None,
            addr_of_mut!((*state).service_val).cast(),
            GATT_PERM_READ,
        ),
        build_attr(
            addr_of!((*state).gatt_chrc_uuid.uuid),
            Some(raw::bt_gatt_attr_read_chrc),
            None,
            addr_of_mut!((*state).characteristic).cast(),
            GATT_PERM_READ,
        ),
        build_attr(
            addr_of!((*state).value_uuid.uuid),
            Some(rust_gatt_read),
            Some(rust_gatt_write),
            core::ptr::null_mut(),
            GATT_PERM_READ | GATT_PERM_WRITE,
        ),
    ];
    (*state).service = raw::bt_gatt_service {
        attrs: (*state).attrs.as_mut_ptr(),
        attr_count: (*state).attrs.len(),
        ..Default::default()
    };
}

fn register_gatt_service() -> Result<()> {
    // SAFETY: startup registers the service once into process-lifetime static
    // storage before Bluetooth is enabled.
    let state = unsafe { GATT_STATE.init() };
    // SAFETY: `state` points at the initialized static GATT state above, and
    // Zephyr retains the service pointer for the rest of the process lifetime.
    error::to_result_void(unsafe { raw::bt_gatt_service_register(addr_of_mut!((*state).service)) })
}

fn on_connected(_conn: Connection, err: u8) {
    info!("Connected, err={}", err);
}

fn on_disconnected(_conn: Connection, reason: u8) {
    info!("Disconnected, reason={}", reason);
}

#[no_mangle]
extern "C" fn rust_gatt_read_value(buf: *mut u8, max_len: u16) -> u16 {
    let value = GATT_VALUE.lock().unwrap();
    let read_len = cmp::min(value.len, max_len as usize);

    // SAFETY: the C bridge passes a writable buffer of at least `max_len`
    // bytes, and `read_len` is clamped to that bound.
    unsafe {
        core::ptr::copy_nonoverlapping(value.bytes.as_ptr(), buf, read_len);
    }

    read_len as u16
}

#[no_mangle]
extern "C" fn rust_gatt_write_value(buf: *const u8, len: u16, _flags: u8) -> isize {
    let write_len = cmp::min(len as usize, GATT_VALUE_MAX);
    let slice =
        // SAFETY: the C bridge validates the incoming length before calling
        // into Rust, so `buf..buf+len` is a valid read-only region.
        unsafe { core::slice::from_raw_parts(buf, write_len) };

    let mut value = GATT_VALUE.lock().unwrap();
    value.len = write_len;
    value.bytes[..write_len].copy_from_slice(slice);

    if let Ok(text) = str::from_utf8(slice) {
        info!("GATT write: {}", text);
    } else {
        info!("GATT write: {} bytes (non-UTF8)", write_len);
    }

    write_len as isize
}

extern "C" fn rust_gatt_read(
    conn: *mut raw::bt_conn,
    attr: *const raw::bt_gatt_attr,
    buf: *mut c_void,
    len: u16,
    offset: u16,
) -> isize {
    let value = GATT_VALUE.lock().unwrap();

    // SAFETY: Zephyr passes back the attribute callback arguments unchanged,
    // and the value buffer/length pair comes from the locked Rust storage.
    unsafe {
        raw::bt_gatt_attr_read(
            conn,
            attr,
            buf,
            len,
            offset,
            value.bytes.as_ptr().cast(),
            value.len as u16,
        )
    }
}

extern "C" fn rust_gatt_write(
    _conn: *mut raw::bt_conn,
    _attr: *const raw::bt_gatt_attr,
    buf: *const c_void,
    len: u16,
    offset: u16,
    flags: u8,
) -> isize {
    if offset != 0 {
        return -(raw::BT_ATT_ERR_INVALID_OFFSET as isize);
    }

    if len as usize > GATT_VALUE_MAX {
        return -(raw::BT_ATT_ERR_INVALID_ATTRIBUTE_LEN as isize);
    }

    rust_gatt_write_value(buf.cast(), len, flags)
}

#[no_mangle]
extern "C" fn rust_main() {
    // SAFETY: `rust_main` is the single startup entrypoint, so the logger is
    // initialized before any concurrent Rust code can run.
    unsafe {
        zephyr::set_logger().unwrap();
    }

    register_gatt_service().unwrap();
    info!("Rust GATT service registered");

    let bt = Bluetooth::enable().unwrap();
    info!("Bluetooth enabled");
    bt.set_connection_callbacks(
        ConnectionCallbacks::new()
            .with_connected(on_connected)
            .with_disconnected(on_disconnected),
    )
    .unwrap();
    info!("Connection callbacks registered");

    let ad = [
        Advertisement::flags(&FLAGS),
        Advertisement::complete_name(b"Rust Zephyr"),
    ];
    let sd: [Advertisement<'static>; 0] = [];

    bt.start_advertising(&AdvertisingParameters::default(), &ad, &sd)
        .unwrap();

    info!("Advertising as Rust Zephyr");
}
