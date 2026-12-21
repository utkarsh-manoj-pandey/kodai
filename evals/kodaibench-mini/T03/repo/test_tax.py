from cart import cart_total
from invoice import invoice_line
from tax import calc_tax


def test_tax():
    assert calc_tax(100) == 10.0
    assert cart_total(100) == 110.0
    assert "+10.0 tax" in invoice_line("book", 100)
