import datetime as dt
import unittest
from decimal import Decimal
from zoneinfo import ZoneInfo

from global_d1_books import ZONES, cheap_cost


def levels(*pairs):
    return [{'price': Decimal(price), 'size': Decimal(size)} for price, size in pairs]


class DepthTests(unittest.TestCase):
    def test_cross_level_sweep(self):
        self.assertEqual(cheap_cost(levels(('.014', '50'), ('.005', '50')), False), Decimal('.95'))

    def test_boundary_is_strict(self):
        self.assertIsNone(cheap_cost(levels(('.001', '10'), ('.011', '90')), False))

    def test_insufficient_or_inactive_liquidity(self):
        self.assertIsNone(cheap_cost(levels(('.001', '99')), False))
        self.assertIsNone(cheap_cost(levels(('.001', '0'), ('.01', '100')), False))

    def test_mirrored_quote(self):
        self.assertEqual(cheap_cost(levels(('.999', '100')), True), Decimal('.1'))
        self.assertIsNone(cheap_cost(levels(('.99', '100')), True))

    def test_clock_change(self):
        zone = ZoneInfo(ZONES['nyc'])
        start = dt.datetime(2026, 11, 1, tzinfo=zone).astimezone(dt.timezone.utc)
        stop = dt.datetime(2026, 11, 2, tzinfo=zone).astimezone(dt.timezone.utc)
        self.assertEqual(stop - start, dt.timedelta(hours=25))
