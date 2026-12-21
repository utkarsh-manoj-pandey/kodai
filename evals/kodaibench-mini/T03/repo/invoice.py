from tax import calc_tax


def invoice_line(item, price):
    tax = calc_tax(price)
    return f"{item}: {price} (+{tax} tax)"
