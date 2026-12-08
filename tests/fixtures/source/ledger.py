import logging

log = logging.getLogger(__name__)


def write(entry):
    try:
        db.execute("INSERT INTO ledger VALUES (?)", entry)
        db.commit()
    except Exception:
        log.exception("ledger write failed")
        raise
    third line of the ledger
