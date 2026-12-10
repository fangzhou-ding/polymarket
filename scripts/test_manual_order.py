import unittest
from unittest.mock import patch
from pathlib import Path
from tempfile import TemporaryDirectory
from contextlib import closing
import base64
import json
import sqlite3
import httpx
from eth_account import Account
from py_clob_client_v2.http_helpers import helpers
from py_clob_client_v2.exceptions import PolyApiException
import manual_order


class ManualOrderTests(unittest.TestCase):
    def setUp(self):
        self.ticket = {"side": "BUY", "token": "123", "identifier": "position_id", "price": "0.4", "shares": 5}
        values = {name: "test" for name in ("POLY_API_KEY", "POLY_API_SECRET", "POLY_API_PASSPHRASE", "POLY_SIGNING_KEY", "POLY_FUNDER")}
        values.update(POLY_MANUAL_LIVE="1", POLY_SIGNATURE_TYPE="2")
        self.enterContext(patch.dict(manual_order.os.environ, values, clear=True))
        self.client = self.enterContext(patch.object(manual_order, "ReceiptClient"))
        self.enterContext(patch.object(manual_order, "checkpoint"))

    def test_disabled_does_not_initialize(self):
        with patch.dict(manual_order.os.environ, {"POLY_MANUAL_LIVE": "0"}):
            self.assertEqual(manual_order.submit_once(self.ticket)["stage"], "not_sent")
        self.client.assert_not_called()

    def test_lost_response_is_not_retried(self):
        self.client.return_value.post_order.side_effect = TimeoutError()
        self.assertEqual(manual_order.submit_once(self.ticket)["stage"], "unknown")
        self.client.return_value.post_order.assert_called_once()

    def test_accepted_is_not_assumed_filled(self):
        self.client.return_value.post_order.return_value = {"success": True, "orderID": "0x" + "a" * 64, "status": "delayed"}
        self.assertEqual(manual_order.submit_once(self.ticket)["status"], "delayed")
        self.assertEqual(self.client.return_value.post_order.call_args.kwargs["order_type"], manual_order.OrderType.FAK)
        self.assertEqual(self.client.return_value.create_order.call_args.args[0].position_id, "123")

    def test_http_rejection_vs_unknown(self):
        for status, text, expected in [(400,"no orders found to match with FAK order","rejected"),(400,"invalid order payload","rejected"),(400,"INVALID_ORDER_DUPLICATED","unknown"),(422,"not enough balance / allowance","rejected"),(401,"Unauthorized","rejected"),(403,"Forbidden","rejected"),(400,"unexpected condition","unknown"),(408,"timeout","unknown"),(429,"rate limited","unknown"),(503,"unavailable","unknown")]:
            with self.subTest(status=status,text=text):
                self.client.return_value.post_order.reset_mock()
                self.client.return_value.post_order.side_effect=PolyApiException(httpx.Response(status,json={"error":text}))
                self.assertEqual(manual_order.submit_once(self.ticket)["stage"],expected)
                self.client.return_value.post_order.assert_called_once()

    def test_success_uses_opaque_id_not_fixed_hex_length(self):
        for order_id in ["0x"+"a"*40,"0x"+"b"*64,"exchange-order:004"]:
            self.assertEqual(manual_order.classify({"success":True,"orderID":order_id,"status":"matched"})["order_id"],order_id)
        self.assertNotIn("order_id",manual_order.classify({"success":True,"orderID":"bad\nid"}))
        self.assertEqual(manual_order.classify({"success":False,"errorMsg":"duplicated"})["stage"],"unknown")

    def test_missing_or_mismatched_lookup_never_posts(self):
        ticket=dict(self.ticket,lookup_id="opaque-id")
        for result in [{}, {"id":"other","asset_id":"123","side":"BUY"},{"id":"opaque-id","asset_id":"123","side":"SELL"}]:
            self.client.return_value.get_order.return_value=result
            self.assertFalse(manual_order.lookup(ticket)["found"])
        self.client.return_value.get_order.side_effect=PolyApiException(httpx.Response(404,json={"error":"not found"}))
        self.assertFalse(manual_order.lookup(ticket)["found"])
        self.client.return_value.post_order.assert_not_called()


class OfflineSignedReceiptTests(unittest.TestCase):
    def test_real_sdk_ack_checkpoint_and_readonly_recovery(self):
        tmp=self.enterContext(TemporaryDirectory()); database=str(Path(tmp)/"ledger.sqlite"); wallet=Account.create()
        values={"POLY_API_KEY":"offline","POLY_API_SECRET":base64.urlsafe_b64encode(b"test").decode(),"POLY_API_PASSPHRASE":"offline","POLY_SIGNING_KEY":wallet.key.hex(),"POLY_FUNDER":wallet.address,"POLY_MANUAL_LIVE":"1","POLY_SIGNATURE_TYPE":"0"}
        self.enterContext(patch.dict(manual_order.os.environ,values,clear=True))
        self.enterContext(patch("socket.socket.connect",side_effect=AssertionError("network disabled")))
        self.enterContext(patch.object(manual_order.ReceiptClient,"get_tick_size",return_value="0.01"))
        poll=self.enterContext(patch.object(manual_order.ClobClient,"_wait_for_resolved_trades",side_effect=AssertionError("no trade polling during submit")))
        with closing(sqlite3.connect(database)) as db, db:
            db.execute("CREATE TABLE manual_tickets(id TEXT PRIMARY KEY,stage TEXT,receipt TEXT)")
            db.executemany("INSERT INTO manual_tickets VALUES(?,'sending','{\"reserved\":2012000}')", [("ack",),("lost",)])
        for case in ["ack","lost"]:
            with self.subTest(case=case):
                calls=[]; candidate=[]
                def exchange(request):
                    calls.append(request.method)
                    if request.method=="GET":
                        self.assertTrue(request.url.path.endswith('/'+candidate[0]));return httpx.Response(200,json={"id":candidate[0],"asset_id":"123","side":"BUY","status":"MATCHED"})
                    self.assertEqual(request.url.path,"/order");body=json.loads(request.content);self.assertEqual(body["orderType"],"FAK");self.assertFalse(body.get("deferExec",False));self.assertTrue(body["order"]["signature"])
                    with closing(sqlite3.connect(database)) as db:
                        saved=json.loads(db.execute("SELECT receipt FROM manual_tickets WHERE id=?",(case,)).fetchone()[0]);candidate.append(saved["lookup_id"]);self.assertRegex(candidate[0],r"^0x[0-9a-fA-F]{64}$");self.assertEqual(saved["reserved"],2012000)
                    if case=="lost":raise httpx.ReadTimeout("offline simulated timeout")
                    return httpx.Response(200,json={"success":True,"orderID":"0x"+"a"*40,"status":"matched","tradeIDs":["pending-trade"]})
                ticket={"ticket_id":case,"database":database,"identifier":"position_id","token":"123","price":"0.4","shares":5,"side":"BUY"}
                with httpx.Client(transport=httpx.MockTransport(exchange)) as transport, patch.object(helpers,"_http_client",transport):
                    outcome=manual_order.submit_once(ticket)
                    self.assertEqual(outcome["stage"],"accepted" if case=="ack" else "unknown")
                    if case=="lost":
                        self.assertTrue(manual_order.lookup(dict(ticket,lookup_id=candidate[0]))["found"])
                    self.assertEqual(manual_order.submit_once(ticket)["stage"],"not_sent")
                    self.assertEqual(calls,["POST"] if case=="ack" else ["POST","GET"])
        poll.assert_not_called()
