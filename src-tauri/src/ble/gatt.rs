//! GATT Service definition for VoiceMind BLE transport.
//!
//! Service UUID: A1B2C3D4-E5F6-7890-ABCD-EF1234567890
//!
//! Characteristics:
//!   VM_CTRL   (...7891) — Write, WriteWithoutResponse — Phone→Mac control commands
//!   VM_STATUS (...7892) — Read, Notify                — Mac→Phone status/results
//!   VM_AUDIO  (...7893) — WriteWithoutResponse        — Phone→Mac compressed audio
//!   VM_META   (...7894) — Read                        — Protocol version, MTU, capabilities

use ble_peripheral_rust::gatt::characteristic::Characteristic;
use ble_peripheral_rust::gatt::properties::{AttributePermission, CharacteristicProperty};
use ble_peripheral_rust::gatt::service::Service;
use ble_peripheral_rust::uuid::ShortUuid;
use uuid::Uuid;

// ---- GATT UUIDs ----

pub const VM_SERVICE_UUID: &str = "A1B2C3D4-E5F6-7890-ABCD-EF1234567890";
pub const VM_CTRL_UUID: &str = "A1B2C3D4-E5F6-7890-ABCD-EF1234567891";
pub const VM_STATUS_UUID: &str = "A1B2C3D4-E5F6-7890-ABCD-EF1234567892";
pub const VM_AUDIO_UUID: &str = "A1B2C3D4-E5F6-7890-ABCD-EF1234567893";
pub const VM_META_UUID: &str = "A1B2C3D4-E5F6-7890-ABCD-EF1234567894";

/// Protocol version reported via VM_META.
pub const PROTOCOL_VERSION: u8 = 1;

fn uuid(s: &str) -> Uuid {
    Uuid::from_string(s)
}

/// Build the VoiceMind GATT service with all characteristics.
pub fn build_vm_service() -> Service {
    Service {
        uuid: uuid(VM_SERVICE_UUID),
        primary: true,
        characteristics: vec![
            // VM_CTRL — Phone→Mac: control commands (pair, start/stop, ping)
            Characteristic {
                uuid: uuid(VM_CTRL_UUID),
                properties: vec![
                    CharacteristicProperty::Write,
                    CharacteristicProperty::WriteWithoutResponse,
                ],
                permissions: vec![AttributePermission::Writeable],
                value: None,
                descriptors: vec![],
            },
            // VM_STATUS — Mac→Phone: status, recognition results, pairing response
            // NOTE: value must be None for Notify characteristics — CoreBluetooth crashes
            // if a cached value is set on a characteristic with Notify property.
            Characteristic {
                uuid: uuid(VM_STATUS_UUID),
                properties: vec![CharacteristicProperty::Read, CharacteristicProperty::Notify],
                permissions: vec![AttributePermission::Readable],
                value: None,
                descriptors: vec![],
            },
            // VM_AUDIO — Phone→Mac: compressed audio stream
            Characteristic {
                uuid: uuid(VM_AUDIO_UUID),
                properties: vec![CharacteristicProperty::WriteWithoutResponse],
                permissions: vec![AttributePermission::Writeable],
                value: None,
                descriptors: vec![],
            },
            // VM_META — Mac→Phone: protocol info (Read-only with cached value)
            Characteristic {
                uuid: uuid(VM_META_UUID),
                properties: vec![CharacteristicProperty::Read],
                permissions: vec![AttributePermission::Readable],
                value: Some(build_meta_value()),
                descriptors: vec![],
            },
        ],
    }
}

/// Build the VM_META characteristic value:
///   Byte 0: protocol version
///   Byte 1-2: max supported MTU (u16 LE) = 185
///   Byte 3: capabilities bitfield (bit0=opus, bit1=pcm_passthrough)
fn build_meta_value() -> Vec<u8> {
    vec![
        PROTOCOL_VERSION,
        185u8,           // MTU low byte
        0u8,             // MTU high byte
        0b0000_0001,     // capabilities: opus supported
    ]
}
