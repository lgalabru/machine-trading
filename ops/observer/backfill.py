"""Find a historical baseline with bounded, restartable finalized discovery."""
import json
import accounts
import swaps

# Match the receipt scan capacity: no more than 50,000 signatures per bootstrap.
PAGES_MAX = 50
PAGE_SIZE = 1000


def restore(file, start_ms):
    file.seek(0)
    pages, before, slot = 0, None, 2**64 - 1
    consumed = 0
    seen = set()
    for _ in range(1000):
        line = file.readline(accounts.RESPONSE_BYTES_MAX + accounts.HEADER_BYTES_MAX + 1)
        if not line:
            return pages, before, slot
        consumed += len(line)
        if consumed > accounts.ARCHIVE_BYTES_MAX or len(line) > accounts.RESPONSE_BYTES_MAX + accounts.HEADER_BYTES_MAX or not line.endswith(b"\n"):
            raise ValueError("invalid bootstrap archive")
        row = json.loads(line)
        if not isinstance(row, dict):
            raise ValueError("invalid bootstrap record")
        if row.get("kind") != "history_page":
            continue
        if row.get("start_ms") != start_ms or not accounts.integer(row.get("page"), pages + 1, pages + 1):
            raise ValueError("bootstrap checkpoint mismatch")
        if len(swaps.decode58(row.get("before"), 64)) != 64 or row["before"] in seen:
            raise ValueError("invalid bootstrap cursor")
        if not accounts.integer(row.get("slot"), 1, slot):
            raise ValueError("invalid bootstrap slot")
        seen.add(row["before"])
        pages, before, slot = row["page"], row["before"], row["slot"]
        if pages >= PAGES_MAX:
            raise ValueError("historical baseline exceeds discovery budget")
    raise ValueError("bootstrap archive record bound exceeded")


def baseline(settings, file, reader, write):
    start_ms = settings["history_start_ms"]
    pages, before, slot = restore(file, start_ms)
    for _ in range(2):
        if pages >= PAGES_MAX:
            raise ValueError("historical baseline exceeds discovery budget")
        options = {"commitment": "finalized", "limit": PAGE_SIZE}
        if before is not None:
            options["before"] = before
        page = reader(settings, "getSignaturesForAddress", [settings["pool"], options])
        if not isinstance(page, list) or not 1 <= len(page) <= PAGE_SIZE:
            raise ValueError("historical coverage unavailable")
        seen = {before}
        for item in page:
            key = item.get("signature") if isinstance(item, dict) else None
            if len(swaps.decode58(key, 64)) != 64 or key in seen:
                raise ValueError("invalid historical signature")
            if not accounts.integer(item.get("slot"), 1, slot):
                raise ValueError("invalid historical slot ordering")
            if not accounts.integer(item.get("blockTime"), 1, 2**53 - 1):
                raise ValueError("historical timestamp unavailable")
            seen.add(key)
            slot = item["slot"]
            if item["blockTime"] * 1000 <= start_ms:
                write(file, {"kind": "baseline", "through_signature": key,
                             "through_slot": slot, "captured_ms": start_ms})
                return key
        if len(page) < PAGE_SIZE:
            raise ValueError("provider cannot cover requested historical start")
        before, pages = page[-1]["signature"], pages + 1
        write(file, {"kind": "history_page", "start_ms": start_ms,
                     "page": pages, "before": before, "slot": slot})
    return None
