from tax import calc_tax


def cart_total(subtotal):
    return round(subtotal + calc_tax(subtotal), 2)
