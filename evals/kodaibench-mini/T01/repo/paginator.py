def paginate(items, page, page_size):
    """Return a 1-indexed page slice from items."""
    if page < 1 or page_size < 1:
        raise ValueError("page and page_size must be >= 1")
    start = page * page_size
    end = start + page_size
    return items[start:end]
