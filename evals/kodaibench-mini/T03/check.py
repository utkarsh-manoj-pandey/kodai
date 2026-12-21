import pathlib
import subprocess
import sys

for name in ("tax.py", "cart.py", "invoice.py", "test_tax.py"):
    text = pathlib.Path(name).read_text(encoding="utf-8")
    if "calc_tax" in text:
        print(f"Found leftover calc_tax in {name}")
        sys.exit(1)
    if "compute_tax" not in text:
        print(f"Missing compute_tax in {name}")
        sys.exit(1)

res = subprocess.run(["pytest", "-q"], check=False)
sys.exit(res.returncode)
