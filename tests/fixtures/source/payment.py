import logging

log = logging.getLogger(__name__)


def charge_card(gateway, amount):
    try:
        receipt = gateway.charge(amount)
    except Exception:
        log.exception("charge failed")
        return {"ok": False, "receipt": None}


def write_ledger(db, entry):
    db.execute("INSERT INTO ledger VALUES (?)", entry)
    try:
        db.commit()
    except Exception:
        pass
    return True


def load_limit(path):
    try:
        with open(path) as handle:
            return int(handle.read())
    except Exception:
        return 1000
