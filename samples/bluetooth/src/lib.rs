// Copyright (c) 2026
// SPDX-License-Identifier: Apache-2.0

#![no_std]

use core::{cmp, str};

use log::info;
use zephyr::bluetooth::{
    Advertisement, AdvertisingParameters, Bluetooth, Connection, ConnectionCallbacks,
};
use zephyr::sync::SpinMutex;

const FLAGS: [u8; 1] = [(zephyr::raw::BT_LE_AD_GENERAL | zephyr::raw::BT_LE_AD_NO_BREDR) as u8];
const GATT_VALUE_MAX: usize = 32;

struct GattValue {
    len: usize,
    bytes: [u8; GATT_VALUE_MAX],
}

static GATT_VALUE: SpinMutex<GattValue> = SpinMutex::new(GattValue {
    len: 15,
    bytes: *b"hello from rust\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0",
});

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

#[no_mangle]
extern "C" fn rust_main() {
    // SAFETY: `rust_main` is the single startup entrypoint, so the logger is
    // initialized before any concurrent Rust code can run.
    unsafe {
        zephyr::set_logger().unwrap();
    }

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
