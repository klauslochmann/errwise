"""Charge orders and keep the ledger."""

import json


def charge(order, gateway):
    try:
        gateway.charge(order["card"], order["amount"])
    except Exception:
        pass
    order["status"] = "paid"
    return order


def save_ledger(path, entries):
    with open(path, "w") as ledger:
        json.dump(entries, ledger)


def load_limits(path):
    try:
        with open(path) as limits:
            return json.load(limits)
    except (OSError, ValueError):
        return {}


def refund(order, gateway):
    response = gateway.refund(order["id"])
    order["status"] = "refunded"
    return order
