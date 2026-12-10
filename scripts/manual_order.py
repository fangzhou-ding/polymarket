import json
import os
import sqlite3
import sys
from contextlib import closing
from urllib.parse import quote

from py_clob_client_v2 import ApiCreds, ClobClient, OrderArgs, OrderType, Side
from py_clob_client_v2.config import get_contract_config
from py_clob_client_v2.exceptions import PolyApiException
from py_clob_client_v2.order_utils import ExchangeOrderBuilderV2


class ReceiptClient(ClobClient):
    def _resolve_transactions_hashes(self, response):
        return response


def account_client():
    signature_type = int(os.environ["POLY_SIGNATURE_TYPE"])
    if signature_type not in (0, 1, 2, 3):
        raise ValueError("unknown signature type")
    creds = ApiCreds(os.environ["POLY_API_KEY"], os.environ["POLY_API_SECRET"], os.environ["POLY_API_PASSPHRASE"])
    return ReceiptClient(host="https://clob.polymarket.com", chain_id=137, key=os.environ["POLY_SIGNING_KEY"], creds=creds, signature_type=signature_type, funder=os.environ["POLY_FUNDER"], retry_on_error=False)


def valid_id(value):
    return isinstance(value, str) and 0 < len(value) <= 256 and value.isprintable() and value == value.strip() and value not in (".", "..")


def denial(message, explicit=False):
    if isinstance(message, dict):
        message = message.get("error") or message.get("errorMsg") or message.get("message")
    text = message.strip().lower() if isinstance(message, str) else ""
    if "duplicat" in text or "already exist" in text or "already submitted" in text:
        return {"stage": "unknown", "reason": "duplicate"}
    if "no orders found to match" in text or "no match" in text and "fak" in text:
        return {"stage": "rejected", "reason": "no_match"}
    if text.startswith(("not enough balance", "insufficient balance", "insufficient allowance", "invalid_order_not_enough_balance")):
        return {"stage": "rejected", "reason": "funds"}
    if text.startswith(("the order owner has to be", "the order signer address has to be")):
        return {"stage": "rejected", "reason": "authorization"}
    if text == "invalid order payload" or "breaks minimum tick size rule" in text or text.startswith(("invalid_order_min_tick_size", "invalid_order_min_size", "invalid signature", "invalid order signature", "invalid_order_expiration", "invalid amount for a marketable buy order")):
        return {"stage": "rejected", "reason": "invalid_order"}
    return {"stage": "rejected", "reason": "exchange_rejected"} if explicit else {"stage": "unknown", "reason": "unconfirmed"}


def classify(response):
    if not isinstance(response, dict):
        return {"stage": "unknown", "reason": "unconfirmed"}
    order_id = response.get("orderID")
    if response.get("success") is False:
        result = denial(response, explicit=True)
    elif response.get("success") is True:
        result = {"stage": "accepted", "status": response.get("status") if response.get("status") in ("live", "matched", "unmatched", "delayed") else None}
    else:
        result = {"stage": "unknown", "reason": "unconfirmed"}
    if valid_id(order_id):
        result["order_id"] = order_id
    return result


def checkpoint(ticket, client, signed):
    candidate = None
    if ticket["identifier"] == "position_id":
        builder = ExchangeOrderBuilderV2(get_contract_config(137).exchange_v3, 137, client.signer, domain_version="3")
        candidate = builder.build_order_hash(builder.build_order_typed_data(signed))
    with closing(sqlite3.connect(ticket["database"], timeout=3)) as db, db:
        updated = db.execute("UPDATE manual_tickets SET receipt=json_set(receipt,'$.lookup_id',?,'$.prepared',1) WHERE id=? AND stage='sending' AND json_extract(receipt,'$.prepared') IS NULL", (candidate, ticket["ticket_id"]))
        if updated.rowcount != 1:
            raise ValueError("ticket not ready")


def submit_once(ticket):
    if os.environ.get("POLY_MANUAL_LIVE") != "1":
        return {"stage": "not_sent"}
    try:
        identifier = ticket["identifier"]
        if identifier not in ("token_id", "position_id") or ticket["side"] not in ("BUY", "SELL"):
            return {"stage": "not_sent"}
        client = account_client()
        signed = client.create_order(OrderArgs(**{identifier: ticket["token"]}, price=float(ticket["price"]), size=ticket["shares"], side=Side.BUY if ticket["side"] == "BUY" else Side.SELL))
        checkpoint(ticket, client, signed)
    except Exception:
        return {"stage": "not_sent"}
    try:
        response = client.post_order(signed, order_type=OrderType.FAK)
        return classify(response)
    except PolyApiException as error:
        if error.status_code in (401, 403):
            return {"stage": "rejected", "reason": "authorization"}
        if error.status_code in (400, 422):
            return denial(error.error_msg)
        return {"stage": "unknown", "reason": "unconfirmed"}
    except Exception:
        return {"stage": "unknown", "reason": "unconfirmed"}


def lookup(ticket):
    order_id = ticket.get("lookup_id")
    if not valid_id(order_id):
        return {"found": False}
    try:
        order = account_client().get_order(quote(order_id, safe=""))
        if not isinstance(order, dict) or order.get("id") != order_id or (order.get("asset_id") or order.get("position_id")) != ticket["token"] or order.get("side") != ticket["side"]:
            return {"found": False}
        status = order.get("status")
        return {"found": True, "order_id": order_id, "status": status if isinstance(status, str) and status.isascii() and status.isprintable() and len(status) <= 40 else None}
    except Exception:
        return {"found": False}


if __name__ == "__main__":
    payload = json.load(sys.stdin)
    operation = payload.get("operation")
    if operation == "lookup":
        result = lookup(payload)
    elif operation == "submit":
        result = submit_once(payload)
    else:
        result = {"stage": "not_sent"}
    print(json.dumps(result))
