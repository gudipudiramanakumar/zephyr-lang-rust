// Copyright (c) 2026
// SPDX-License-Identifier: Apache-2.0

#![no_std]

use log::info;
use zephyr::bluetooth::{
    Advertisement, AdvertisingParameters, Bluetooth, Connection, ConnectionCallbacks,
};

const FLAGS: [u8; 1] = [(zephyr::raw::BT_LE_AD_GENERAL | zephyr::raw::BT_LE_AD_NO_BREDR) as u8];

fn on_connected(_conn: Connection, err: u8) {
    info!("Connected, err={}", err);
}

fn on_disconnected(_conn: Connection, reason: u8) {
    info!("Disconnected, reason={}", reason);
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
