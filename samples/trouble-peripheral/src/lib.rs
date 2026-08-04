// Copyright (c) 2026
// SPDX-License-Identifier: Apache-2.0

//! A BLE peripheral where Zephyr provides the controller and the Rust
//! `trouble-host` stack provides the Bluetooth host.
//!
//! Zephyr's HCI RAW channel hands the controller over to this application,
//! which reaches it through `zephyr::bluetooth::hci_raw`. Because that channel
//! can only be waited on by blocking a thread, a dedicated Zephyr thread
//! forwards controller packets into the async transport while an Embassy
//! executor runs the host and the peripheral role.

#![no_std]

use core::ffi::{c_int, c_void};

use bt_hci::controller::ExternalController;
use embassy_futures::join::{join, join3};
use embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex;
use embassy_sync::signal::Signal;
use embassy_time::{Duration, Timer};
use static_cell::StaticCell;
use trouble_host::prelude::*;
use zephyr::bluetooth::hci_raw::{Error as HciError, HciRawTransport};
use zephyr::embassy::Executor;

const CONNECTIONS_MAX: usize = 1;
const L2CAP_CHANNELS_MAX: usize = 2;
const HCI_RX_THREAD_STACK_SIZE: usize = 2048;
const EXECUTOR_THREAD_STACK_SIZE: usize = 6144;

/// The Embassy executor runs below Zephyr's controller threads, so controller
/// work proceeds while async tasks wait on HCI responses.
const EXECUTOR_THREAD_PRIORITY: c_int = 6;
/// The forwarder runs below the executor, so a full receive queue yields to the
/// host that drains it.
const HCI_RX_THREAD_PRIORITY: c_int = 7;

/// A controller may still be completing its lower-layer startup when Zephyr
/// returns from enabling the HCI RAW channel.
const CONTROLLER_SETTLE: Duration = Duration::from_millis(25);
/// Recovery window a controller may need after the startup reset.
const CONTROLLER_RESET_RECOVERY: Duration = Duration::from_millis(250);
/// Window reserved for the host runner's controller startup sequence.
///
/// A controller that grants a single HCI command credit cannot serve the host's
/// startup commands and an advertising request at the same time.
/// `trouble-host` does not expose a startup-complete signal yet, see
/// <https://github.com/embassy-rs/trouble/pull/652>.
const HOST_STARTUP: Duration = Duration::from_secs(1);

/// The Rust host's view of the controller behind Zephyr's HCI RAW channel.
///
/// The single command slot matches a controller that reports one HCI command
/// credit, and keeps command completion state from being shared across unused
/// slots.
type Controller = ExternalController<&'static HciRawTransport, 1>;

#[gatt_server]
struct Server {
    #[allow(dead_code)]
    rust_service: RustService,
}

#[gatt_service(uuid = "12345678-9abc-4def-8123-456789abcdef")]
struct RustService {
    #[characteristic(uuid = "12345679-9abc-4def-8123-456789abcdef", read, write, notify)]
    message: [u8; 20],
}

static EXECUTOR: StaticCell<Executor> = StaticCell::new();
static SERVER: StaticCell<Server<'static>> = StaticCell::new();
static RESOURCES: StaticCell<
    HostResources<Controller, DefaultPacketPool, CONNECTIONS_MAX, L2CAP_CHANNELS_MAX>,
> = StaticCell::new();
static TX_START: Signal<CriticalSectionRawMutex, ()> = Signal::new();

zephyr::kobj_define! {
    static HCI_RX_THREAD: StaticThread;
    static HCI_RX_STACK: ThreadStack<HCI_RX_THREAD_STACK_SIZE>;
    static EXECUTOR_THREAD: StaticThread;
    static EXECUTOR_STACK: ThreadStack<EXECUTOR_THREAD_STACK_SIZE>;
}

#[no_mangle]
extern "C" fn rust_main() {
    // SAFETY: Zephyr initializes the UART console before invoking Rust.
    if unsafe { zephyr::set_logger() }.is_err() {
        zephyr::printkln!("rust trouble: logger setup failed");
        return;
    }

    let mut thread = EXECUTOR_THREAD
        .init_once(EXECUTOR_STACK.init_once(()).unwrap())
        .unwrap();
    thread.set_priority(EXECUTOR_THREAD_PRIORITY);
    // SAFETY: the entrypoint owns the process-wide executor and receives no
    // borrowed state through Zephyr's raw thread arguments.
    unsafe {
        thread.simple_spawn(
            Some(executor_thread),
            core::ptr::null_mut(),
            core::ptr::null_mut(),
            core::ptr::null_mut(),
        );
    }
}

unsafe extern "C" fn executor_thread(_: *mut c_void, _: *mut c_void, _: *mut c_void) {
    let executor = EXECUTOR.init(Executor::new());
    executor.run(|spawner| spawner.spawn(main()).unwrap())
}

unsafe extern "C" fn hci_rx_thread(_: *mut c_void, _: *mut c_void, _: *mut c_void) {
    HciRawTransport::run_enabled_rx_blocking()
}

#[embassy_executor::task]
async fn main() {
    let transport = match HciRawTransport::enable() {
        Ok(transport) => transport,
        Err(error) => {
            zephyr::printkln!("rust trouble: HCI RAW enable failed: {:?}", error);
            return;
        }
    };

    // Transport initialization contract: let the controller finish its own
    // startup, reset it while its response can still be consumed
    // synchronously, and only then start the forwarder that hands the
    // transport to the host.
    Timer::after(CONTROLLER_SETTLE).await;
    if let Err(error) = transport.reset_for_external_host() {
        zephyr::printkln!("rust trouble: controller startup reset failed: {:?}", error);
        return;
    }
    Timer::after(CONTROLLER_RESET_RECOVERY).await;

    let mut rx_thread = HCI_RX_THREAD
        .init_once(HCI_RX_STACK.init_once(()).unwrap())
        .unwrap();
    rx_thread.set_priority(HCI_RX_THREAD_PRIORITY);
    // SAFETY: this fixed entrypoint uses only HciRawTransport's process-wide
    // static RAW channel, which has been enabled above.
    unsafe {
        rx_thread.simple_spawn(
            Some(hci_rx_thread),
            core::ptr::null_mut(),
            core::ptr::null_mut(),
            core::ptr::null_mut(),
        );
    }

    let resources = RESOURCES.init(HostResources::new());
    // Advertise from the controller's own public address; a peripheral does not
    // need a static random address.
    let stack = trouble_host::new(ExternalController::new(transport), resources).build();
    let runner = stack.runner();
    let mut peripheral = stack.peripheral();
    let server = SERVER.init(
        Server::new_with_config(GapConfig::Peripheral(PeripheralConfig {
            name: "Rust Trouble",
            appearance: &appearance::UNKNOWN,
        }))
        .unwrap(),
    );

    join(host_task(runner), async {
        Timer::after(HOST_STARTUP).await;
        loop {
            match advertise(&mut peripheral, server).await {
                Ok(connection) => gatt_events(&connection, server).await,
                Err(error) => zephyr::printkln!("rust trouble: advertise error: {:?}", error),
            }
        }
    })
    .await;
}

async fn host_task(runner: Runner<'_, Controller, DefaultPacketPool>) {
    // The control runner needs the single HCI command credit for its startup
    // sequence, so the TX runner is held back until advertising is up.
    let (mut rx, mut control, tx) = runner.split();
    let (rx_result, control_result, tx_result) =
        join3(rx.run(), control.run(), delayed_tx(tx)).await;
    zephyr::printkln!("rust trouble: RX runner exited: {:?}", rx_result);
    zephyr::printkln!("rust trouble: control runner exited: {:?}", control_result);
    zephyr::printkln!("rust trouble: TX runner exited: {:?}", tx_result);
}

async fn delayed_tx(
    mut tx: TxRunner<'_, Controller, DefaultPacketPool>,
) -> Result<(), BleHostError<HciError>> {
    TX_START.wait().await;
    tx.run().await
}

async fn advertise<'a>(
    peripheral: &mut Peripheral<'a, Controller, DefaultPacketPool>,
    server: &'static Server<'static>,
) -> Result<GattConnection<'a, 'a, DefaultPacketPool>, BleHostError<HciError>> {
    let mut data = [0; 31];
    let len = AdStructure::encode_slice(
        &[
            AdStructure::Flags(LE_GENERAL_DISCOVERABLE | BR_EDR_NOT_SUPPORTED),
            AdStructure::CompleteLocalName(b"Rust Trouble"),
        ],
        &mut data,
    )?;
    let advertiser = peripheral
        .advertise(
            &Default::default(),
            Advertisement::ConnectableScannableUndirected {
                adv_data: &data[..len],
                scan_data: &[],
            },
        )
        .await?;
    zephyr::printkln!("rust trouble: advertising as Rust Trouble");
    TX_START.signal(());
    Ok(advertiser.accept().await?.with_attribute_server(server)?)
}

async fn gatt_events(
    connection: &GattConnection<'_, '_, DefaultPacketPool>,
    server: &'static Server<'static>,
) {
    zephyr::printkln!("rust trouble: connected");
    loop {
        match connection.next().await {
            GattConnectionEvent::Disconnected { reason } => {
                zephyr::printkln!("rust trouble: disconnected: {:?}", reason);
                return;
            }
            GattConnectionEvent::Gatt { event } => {
                let reply = match event {
                    GattEvent::Write(event) => {
                        if event.handle() == server.rust_service.message.handle {
                            event.with_data(|offset, data| {
                                zephyr::printkln!(
                                    "rust trouble: GATT write at {}: {:?}",
                                    offset,
                                    data
                                );
                            });
                        }
                        event.accept()
                    }
                    event => event.accept(),
                };
                if let Ok(reply) = reply {
                    let _ = reply.send().await;
                }
            }
            _ => {}
        }
    }
}
