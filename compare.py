import csv
import sys

from pathlib import Path
from itertools import zip_longest

root = Path(sys.argv[1])

fields = (
    "bar_server",
    "bar_utc",
    "direction",
    "close",
    "atr",
    "value",
    "blocked_by",
    "action",
)


def read_signals(path):
    with path.open(newline="") as f:
        reader = csv.reader(f)
        next(reader)

        for row in reader:
            if len(row) != len(fields):
                raise ValueError(f"Invalid row: {row}")

            for i in (0, 1):
                row[i] = row[i][:11] + row[i][11:].replace(".", ":")

            yield dict(zip(fields, row))


name = "XauScalp_XAUUSD_tester_signals.csv"

cpp = read_signals(root / "cpp" / name)
rust = read_signals(root / "rust" / name)

for i, (a, b) in enumerate(zip_longest(cpp, rust), start=2):
    if a != b:
        print(f"First mismatch at line {i}")
        print("C++ :", a)
        print("Rust:", b)

        if a is not None and b is not None:
            print("\nDifferent fields:")

            for key in fields:
                if a[key] != b[key]:
                    print(f"{key}: {a[key]} != {b[key]}")

        break
else:
    print("All signals match")
