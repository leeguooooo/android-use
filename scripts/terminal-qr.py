"""Render only the public README QR. No pairing inputs or network access."""
from pathlib import Path
import xml.etree.ElementTree as ET

root = Path(__file__).resolve().parents[1]
svg = ET.parse(root / "docs/companion-download.svg").getroot()
pattern = svg.find(".//*[@id='Pattern']")
assert svg.get("viewBox") == "0 0 45 45" and pattern.get("transform") == "translate(4,4)"
black = {(int(cell.attrib["x"]) + 4, int(cell.attrib["y"]) + 4) for cell in pattern}
# Foreground white, background black. Two square modules per terminal cell.
rows = ["".join("█▄▀ "[(int((x, y) in black) + 2 * int((x, y + 1) in black))]
                for x in range(45)) for y in range(0, 45, 2)]
(root / "src/companion-download.txt").write_bytes(("\n".join(rows) + "\n").encode())
