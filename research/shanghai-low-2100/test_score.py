import datetime as dt
import json
import unittest
import zipfile
from unittest.mock import patch

import score


class CutoffTests(unittest.TestCase):
    def setUp(self):
        self.day = dt.date(2026, 12, 9)
        self.event = score.inventory()[self.day]
        archive = self.enterContext(zipfile.ZipFile(score.ROOT / "evidence.zip"))
        self.inputs = zipfile.Path(archive, "inputs/")

    def predict(self):
        return score.prediction(self.day, self.event, self.inputs)

    def test_rank_without_settlement_fields(self):
        expected = self.predict()
        for market in self.event["markets"]:
            for field in ("outcomePrices", "resolutionStatus", "umaResolutionStatus", "closed"):
                market.pop(field, None)
        self.assertEqual(self.predict(), expected)

    def test_late_forecast_and_future_market_price(self):
        read = score.read
        token = json.loads(self.event["markets"][0]["clobTokenIds"])[0]
        cutoff = dt.datetime(2026, 12, 8, 21, tzinfo=score.SH)
        for kind in ("06", "market"):
            with self.subTest(kind=kind):
                def altered(inputs, day, key):
                    data = read(inputs, day, key)
                    if key == kind == "06":
                        data["files"][-1] = (cutoff + dt.timedelta(seconds=1)).isoformat()
                    if key == kind == "market":
                        data["values"][token] = [cutoff.timestamp() + 1, 0.99]
                    return data

                with patch.object(score, "read", altered), self.assertRaises(ValueError):
                    self.predict()
