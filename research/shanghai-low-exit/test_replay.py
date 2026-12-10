import unittest
from decimal import Decimal as D

from replay import bounds, probability, replay, summarize, sweep


class ExecutionTests(unittest.TestCase):
    def test_buy_sorts_levels_caps_price_and_participation(self):
        levels = [(".12","200"),(".10","50"),(".09","80")]
        self.assertEqual(sweep(levels,D(22),D(".01"),True), (D(22),D("2.0"),D(".01818")))

    def test_censored_exit_keeps_cost_and_position(self):
        market = dict(yes="a",band="9°C",rate=.01,minimum=5,winner=0)
        day = dict(day="2026-12-09", forecast=dict(hourly_utc={"00":9}),
                   markets=[market], entry=dict(books={"a":{"asks":[[".10","100"]]}}),
                   exit=dict(books={}))
        result = summarize(replay([day],D(".08"),True))
        self.assertEqual(result["bought"],25)
        self.assertEqual(result["missing"],1)
        self.assertEqual(result["realized"],0)
        self.assertEqual(result["cash_floor"],-D("2.5225"))
        day["exit"]["books"]["a"]={"bids":[[".20","40"]]}
        row = replay([day],D(".08"),True)[0]
        self.assertEqual(row["sold"],10)
        self.assertEqual(row["realized"],D(".975"))
        self.assertFalse(row["flat"])

    def test_half_degree_and_open_tails(self):
        bands=["-9°C or below","-8°C","-7°C or higher"]
        self.assertFalse(bounds(bands[0])[0] <= -8.5 < bounds(bands[0])[1])
        self.assertTrue(bounds(bands[1])[0] <= -8.5 < bounds(bands[1])[1])
        self.assertAlmostEqual(sum(probability(b,-8.5) for b in bands),1)


if __name__=="__main__":
    unittest.main()
