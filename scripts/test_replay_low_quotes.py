import datetime as dt
import unittest
from decimal import Decimal
from unittest.mock import patch

from replay_low_quotes import LIMIT, ZONE, scan_marks, signal


class HistoricalQuoteTests(unittest.TestCase):
    def test_full_book_uses_sell_levels_only(self):
        best, size = signal('book', {'asks': [dict(price=Decimal('.01'),size=1000),
                                               dict(price=LIMIT,size=70),dict(price=LIMIT,size=30)]})
        self.assertEqual((best,size),(LIMIT,100))

    def test_price_update_must_supply_size_on_that_sell_level(self):
        for side, price in [('BUY',LIMIT),('SELL',Decimal('.02'))]:
            self.assertEqual(signal('price_change',dict(side=side,price=price,size=500,best_ask=LIMIT)),(LIMIT,None))
        self.assertEqual(signal('price_change',dict(side='SELL',price=LIMIT,size=0,best_ask=LIMIT)),(LIMIT,0))

    def test_marks_ignore_observations_outside_predeclared_window(self):
        import json
        day = dt.date(2026,12,9)
        start = int(dt.datetime(2026,12,8,tzinfo=ZONE).timestamp())
        markets = [{'conditionId':str(cid),'groupItemTitle':label,'outcomes':'["Yes","No"]',
                    'clobTokenIds':json.dumps([str(cid),'x']),'outcomePrices':json.dumps(prices),
                    'createdAt':'2026-12-01T00:00:00Z','closedTime':'2026-12-10T00:00:00Z',
                    'closed':True,'resolutionStatus':'resolved'} for cid,label,prices in
                   [(1,'12°C',['1','0']),(2,'13°C',['0','1'])]]
        data = {'history':{'1':[{'t':start-1,'p':0.001},{'t':start,'p':0.1},{'t':start+86400,'p':0.001}],
                           '2':[{'t':start+2,'p':0.001}]}}
        def run():
            with patch('replay_low_quotes.download',side_effect=[json.dumps({'markets':markets}),json.dumps(data)]):
                return scan_marks(day)
        rows = run()
        self.assertIsNone(rows[0]['first_target'])
        self.assertTrue(rows[0]['won'])
        self.assertTrue(rows[1]['first_target'])
        for market in markets:
            market['outcomePrices'] = json.dumps(json.loads(market['outcomePrices'])[::-1])
        new_rows = run()
        self.assertEqual([row['first_target'] for row in rows],[row['first_target'] for row in new_rows])
        self.assertTrue(new_rows[1]['won'])


if __name__ == '__main__':
    unittest.main()
