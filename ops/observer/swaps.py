#!/usr/bin/env python3
"""Decode finalized DAMM v2 CPI swap events. No wallet keys or trading authority."""
import hashlib
import struct

# Solana's transaction packet bounds instruction payloads; cap untrusted RPC arrays too.
KEYS_MAX = 256
INNER_GROUPS_MAX = 64
INSTRUCTIONS_MAX = 1024
DATA_BYTES_MAX = 1232
BASE58 = "123456789ABCDEFGHJKLMNPQRSTUVWXYZabcdefghijkmnopqrstuvwxyz"
PROGRAM = "cpamdpZCGKUy5JxQXB4dcpGPiikHawvSWAd6mEn1sGG"
EVENT_CPI = bytes([228, 69, 165, 46, 81, 203, 154, 29])
SWAP_EVENT = hashlib.sha256(b"event:EvtSwap2").digest()[:8]
# EvtSwap2: pool, three flags, SwapParameters2, SwapResult2, six u64 fields.
EVENT_BYTES = 188


def decode58(text, limit=DATA_BYTES_MAX):
    if not isinstance(text, str) or len(text) > limit * 2:
        raise ValueError("base58 input exceeds bounds")
    value = 0
    for char in text:
        if char not in BASE58:
            raise ValueError("invalid base58 input")
        value = value * 58 + BASE58.index(char)
    leading = len(text) - len(text.lstrip("1"))
    size = (value.bit_length() + 7) // 8
    if leading + size > limit:
        raise ValueError("decoded input exceeds bounds")
    return bytes(leading) + value.to_bytes(size, "big")


def encode58(data):
    if not isinstance(data, bytes) or len(data) > DATA_BYTES_MAX:
        raise ValueError("base58 source exceeds bounds")
    value = int.from_bytes(data, "big")
    result = ""
    while value:
        value, remainder = divmod(value, 58)
        result = BASE58[remainder] + result
    return "1" * (len(data) - len(data.lstrip(b"\x00"))) + result


def event(data, pool):
    if data[:8] != EVENT_CPI or data[8:16] != SWAP_EVENT:
        return None
    data = data[8:]
    if len(data) != EVENT_BYTES:
        raise ValueError("unsupported DAMM swap event layout")
    if data[8:40] != decode58(pool, 32):
        return None
    direction, fee_mode, referral = data[40:43]
    swap_mode = data[59]
    if direction > 1 or fee_mode > 2 or referral > 1 or swap_mode > 2:
        raise ValueError("unsupported DAMM swap flags")
    amount_in, amount_out_included, amount_out, timestamp, reserve_a, reserve_b = struct.unpack_from("<6Q", data, 140)
    if not amount_in or not amount_out or not timestamp or amount_out > amount_out_included:
        raise ValueError("invalid DAMM swap amounts or time")
    return {"direction": "a_to_b" if direction == 0 else "b_to_a",
            "input_units": str(amount_in), "output_units": str(amount_out),
            "output_before_transfer_fee_units": str(amount_out_included),
            "timestamp_seconds": timestamp, "reserve_a_units": str(reserve_a),
            "reserve_b_units": str(reserve_b)}


def transaction(wire, signature, pool, excluded_signers):
    """Caller must fetch this exact signature with finalized commitment.

    CPI event program identity comes from resolved transaction account keys, not
    arbitrary log text. Every signer is considered when excluding operator trades.
    Returned quantities are raw token units, not USDC prices or completed bars.
    """
    if not isinstance(wire, dict) or (type(wire.get("version")) is not int and wire.get("version") != "legacy") or wire.get("version") not in (0, 1, "legacy"):
        raise ValueError("missing transaction or unsupported version")
    tx, meta = wire.get("transaction"), wire.get("meta")
    if not isinstance(tx, dict) or not isinstance(meta, dict):
        raise ValueError("missing transaction evidence")
    signatures = tx.get("signatures")
    if not isinstance(signatures, list) or not signatures or signatures[0] != signature:
        raise ValueError("transaction signature mismatch")
    if len(decode58(signature, 64)) != 64:
        raise ValueError("invalid transaction signature")
    message = tx.get("message")
    if not isinstance(message, dict) or not isinstance(message.get("header"), dict):
        raise ValueError("invalid transaction message")
    static = message.get("accountKeys")
    loaded = meta.get("loadedAddresses", {})
    if not isinstance(static, list) or not isinstance(loaded, dict):
        raise ValueError("missing account keys")
    writable, readonly = loaded.get("writable", []), loaded.get("readonly", [])
    if not isinstance(writable, list) or not isinstance(readonly, list):
        raise ValueError("invalid loaded addresses")
    if wire["version"] == 1 and (not isinstance(message.get("transactionConfig"), dict) or writable or readonly or "addressTableLookups" in message):
        raise ValueError("invalid v1 transaction message")
    keys = static + writable + readonly
    if not 1 <= len(keys) <= KEYS_MAX or any(len(decode58(key, 32)) != 32 for key in keys):
        raise ValueError("invalid resolved keys")
    required = message.get("header", {}).get("numRequiredSignatures")
    if type(required) is not int or not 1 <= required <= len(static) or required != len(signatures):
        raise ValueError("invalid signer count")
    if "err" not in meta:
        raise ValueError("missing transaction result")
    if meta["err"] is not None:
        return []
    groups = meta.get("innerInstructions")
    if not isinstance(groups, list) or len(groups) > INNER_GROUPS_MAX:
        raise ValueError("inner instruction evidence unavailable")
    instructions = []
    for group in groups:
        if not isinstance(group, dict):
            raise ValueError("invalid inner instruction group")
        items = group.get("instructions")
        if not isinstance(items, list) or len(instructions) + len(items) > INSTRUCTIONS_MAX:
            raise ValueError("inner instruction bound exceeded")
        instructions.extend(items)
    own = any(key in excluded_signers for key in static[:required])
    result = []
    for index, instruction in enumerate(instructions):
        if not isinstance(instruction, dict):
            raise ValueError("invalid inner instruction")
        program = instruction.get("programIdIndex")
        if type(program) is not int or not 0 <= program < len(keys):
            raise ValueError("invalid instruction program index")
        if keys[program] != PROGRAM:
            continue
        swap = event(decode58(instruction.get("data")), pool)
        if swap is not None:
            result.append({**swap, "event_index": index, "operator_trade": own})
    return result
