import io
import pathlib
import subprocess
import sys
import tokenize


def code_identifiers(source: str) -> set[str]:
    names: set[str] = set()
    tokens = tokenize.generate_tokens(io.StringIO(source).readline)
    for tok in tokens:
        if tok.type == tokenize.NAME:
            names.add(tok.string)
    return names


for name in ("tax.py", "cart.py", "invoice.py", "test_tax.py"):
    text = pathlib.Path(name).read_text(encoding="utf-8")
    idents = code_identifiers(text)
    if "calc_tax" in idents:
        print(f"Found leftover calc_tax identifier in {name}")
        sys.exit(1)
    if "compute_tax" not in idents:
        print(f"Missing compute_tax identifier in {name}")
        sys.exit(1)

res = subprocess.run(["pytest", "-q"], check=False)
sys.exit(res.returncode)
