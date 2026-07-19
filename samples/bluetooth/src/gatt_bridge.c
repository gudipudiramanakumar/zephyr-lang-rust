// Copyright (c) 2026
// SPDX-License-Identifier: Apache-2.0

#include <stdint.h>

#include <zephyr/bluetooth/att.h>
#include <zephyr/bluetooth/conn.h>
#include <zephyr/bluetooth/gatt.h>
#include <zephyr/bluetooth/uuid.h>

#define RUST_GATT_VALUE_MAX 32

extern uint16_t rust_gatt_read_value(uint8_t *buf, uint16_t max_len);
extern ssize_t rust_gatt_write_value(const uint8_t *buf, uint16_t len, uint8_t flags);

static const struct bt_uuid_128 rust_service_uuid = BT_UUID_INIT_128(
	BT_UUID_128_ENCODE(0x12345678, 0x9abc, 0x4def, 0x8123, 0x456789abcdef));
static const struct bt_uuid_128 rust_value_uuid = BT_UUID_INIT_128(
	BT_UUID_128_ENCODE(0x12345679, 0x9abc, 0x4def, 0x8123, 0x456789abcdef));

static ssize_t rust_sample_read(struct bt_conn *conn, const struct bt_gatt_attr *attr,
				void *buf, uint16_t len, uint16_t offset)
{
	uint8_t value[RUST_GATT_VALUE_MAX];
	uint16_t value_len = rust_gatt_read_value(value, sizeof(value));

	return bt_gatt_attr_read(conn, attr, buf, len, offset, value, value_len);
}

static ssize_t rust_sample_write(struct bt_conn *conn, const struct bt_gatt_attr *attr,
				 const void *buf, uint16_t len, uint16_t offset, uint8_t flags)
{
	ARG_UNUSED(conn);
	ARG_UNUSED(attr);

	if (offset != 0U) {
		return BT_GATT_ERR(BT_ATT_ERR_INVALID_OFFSET);
	}

	if (len > RUST_GATT_VALUE_MAX) {
		return BT_GATT_ERR(BT_ATT_ERR_INVALID_ATTRIBUTE_LEN);
	}

	return rust_gatt_write_value(buf, len, flags);
}

BT_GATT_SERVICE_DEFINE(rust_sample_svc,
	BT_GATT_PRIMARY_SERVICE(&rust_service_uuid),
	BT_GATT_CHARACTERISTIC(&rust_value_uuid.uuid,
			       BT_GATT_CHRC_READ | BT_GATT_CHRC_WRITE,
			       BT_GATT_PERM_READ | BT_GATT_PERM_WRITE,
			       rust_sample_read, rust_sample_write, NULL),
);
