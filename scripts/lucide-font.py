"""Build the bundled icon subset from an unpacked lucide-static package."""

import argparse
import re
import shutil
from pathlib import Path

from fontTools import subset
from fontTools.ttLib import TTFont


ROOT = Path(__file__).resolve().parents[1]
FONTS = ROOT / "assets/fonts"


def build(package: Path) -> None:
    source = (ROOT / "crates/kerframe-design/src/icons.rs").read_text()
    codes = {int(code, 16) for code in re.findall(r"=> '\\u\{([0-9a-f]+)\}'", source)}
    font = TTFont(package / "font/lucide.ttf", recalcTimestamp=False)
    if not codes or not codes.issubset(font.getBestCmap()):
        raise ValueError("Lucide code points do not match the icon catalogue")

    # The editor addresses glyphs directly. Name ligatures would retain unused letters.
    if "GSUB" in font:
        del font["GSUB"]
    selection = subset.Subsetter()
    selection.populate(unicodes=codes)
    selection.subset(font)

    # Swash uses the left side bearing as the ink origin. The upstream font
    # sets it to zero even for narrow shapes inside the square advance.
    side = font["head"].unitsPerEm
    outlines = font["glyf"]
    for name in font.getBestCmap().values():
        glyph = outlines[name]
        glyph.recalcBounds(outlines)
        dx = round((side - glyph.xMin - glyph.xMax) / 2)
        dy = round((side - glyph.yMin - glyph.yMax) / 2)
        glyph.coordinates.translate((dx, dy))
        glyph.recalcBounds(outlines)
        font["hmtx"][name] = (side, glyph.xMin)

    for record in font["name"].names:
        if record.nameID in (1, 3, 4, 6):
            record.string = "KerframeLucide".encode(record.getEncoding())

    font.save(FONTS / "Lucide.ttf")
    shutil.copyfile(package / "LICENSE", FONTS / "Lucide-LICENSE")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("package", type=Path)
    build(parser.parse_args().package)
