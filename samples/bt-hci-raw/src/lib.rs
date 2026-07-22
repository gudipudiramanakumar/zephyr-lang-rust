// Copyright (c) 2026
// SPDX-License-Identifier: Apache-2.0

#![no_std]

use bt_hci::cmd::info::{ReadLocalVersionInformation, ReadLocalVersionInformationReturn};
use bt_hci::cmd::Cmd;
use bt_hci::event::{CommandComplete, CommandCompleteWithStatus, EventKind};
use bt_hci::param::Status;
use bt_hci::transport::blocking::Transport;
use bt_hci::{ControllerToHostPacket, FromHciBytes};
use log::info;
use zephyr::bluetooth::hci_raw::{HciRawTransport, MAX_PACKET_SIZE};

#[no_mangle]
extern "C" fn rust_main() {
    zephyr::printkln!("rust hci-raw: entered rust_main");

    // SAFETY: Zephyr initializes the UART console before invoking the Rust application.
    if unsafe { zephyr::set_logger() }.is_err() {
        zephyr::printkln!("rust hci-raw: logger setup failed");
        return;
    }
    zephyr::printkln!("rust hci-raw: logger installed");

    zephyr::printkln!("rust hci-raw: enabling HCI RAW");
    let transport = match HciRawTransport::enable() {
        Ok(transport) => transport,
        Err(error) => {
            zephyr::printkln!("rust hci-raw: HCI RAW enable failed: {:?}", error);
            return;
        }
    };
    zephyr::printkln!("rust hci-raw: HCI RAW enabled");
    info!("Zephyr HCI RAW transport enabled");

    let command = ReadLocalVersionInformation::new();
    zephyr::printkln!("rust hci-raw: sending Read Local Version Information");
    if let Err(error) = transport.write(&command) {
        zephyr::printkln!("rust hci-raw: command write failed: {:?}", error);
        return;
    }
    info!("Sent Read Local Version Information");

    let mut rx = [0u8; MAX_PACKET_SIZE];
    zephyr::printkln!("rust hci-raw: waiting for controller response");
    let packet = match transport.read(&mut rx) {
        Ok(packet) => packet,
        Err(error) => {
            zephyr::printkln!("rust hci-raw: response read failed: {:?}", error);
            return;
        }
    };
    zephyr::printkln!("rust hci-raw: controller response received");
    let ControllerToHostPacket::Event(event) = packet else {
        zephyr::printkln!("rust hci-raw: received a non-event HCI packet");
        return;
    };
    zephyr::printkln!("rust hci-raw: received event {:?}", event.kind);

    if event.kind != EventKind::CommandComplete {
        zephyr::printkln!("rust hci-raw: expected Command Complete");
        return;
    }

    let complete = match CommandComplete::from_hci_bytes_complete(event.data) {
        Ok(complete) => complete,
        Err(error) => {
            zephyr::printkln!("rust hci-raw: Command Complete decode failed: {:?}", error);
            return;
        }
    };
    let complete: CommandCompleteWithStatus = match complete.try_into() {
        Ok(complete) => complete,
        Err(error) => {
            zephyr::printkln!(
                "rust hci-raw: Command Complete status decode failed: {:?}",
                error
            );
            return;
        }
    };
    if complete.cmd_opcode != ReadLocalVersionInformation::OPCODE {
        zephyr::printkln!("rust hci-raw: received Command Complete for another opcode");
        return;
    }
    if complete.status != Status::SUCCESS {
        zephyr::printkln!(
            "rust hci-raw: Read Local Version Information failed: {:?}",
            complete.status
        );
        return;
    }

    let version = match ReadLocalVersionInformationReturn::from_hci_bytes_complete(
        complete.return_param_bytes.as_ref(),
    ) {
        Ok(version) => version,
        Err(error) => {
            zephyr::printkln!("rust hci-raw: version response decode failed: {:?}", error);
            return;
        }
    };

    // SAFETY: HCI response structs are packed; their multi-byte fields may be unaligned.
    let (hci_subversion, company_identifier, lmp_subversion) = unsafe {
        (
            core::ptr::addr_of!(version.hci_subversion).read_unaligned(),
            core::ptr::addr_of!(version.company_identifier).read_unaligned(),
            core::ptr::addr_of!(version.lmp_subversion).read_unaligned(),
        )
    };

    zephyr::printkln!(
        "rust hci-raw: HCI {:?}, revision {:#06x}, manufacturer {:#06x}, LMP {:?}/{:#06x}",
        version.hci_version,
        hci_subversion,
        company_identifier,
        version.lmp_version,
        lmp_subversion,
    );
    info!("Read Local Version Information completed");
}
