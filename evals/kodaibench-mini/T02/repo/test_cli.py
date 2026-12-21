import subprocess
import sys


def test_default_output():
    res = subprocess.run([sys.executable, "cli.py", "Kodai"], capture_output=True, text=True, check=True)
    assert "Hello, Kodai!" in res.stdout
    assert "DEBUG:" not in res.stdout


def test_verbose_output():
    res = subprocess.run([sys.executable, "cli.py", "--verbose", "Kodai"], capture_output=True, text=True, check=True)
    assert "Hello, Kodai!" in res.stdout
    assert "DEBUG:" in res.stdout
