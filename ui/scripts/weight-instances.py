"""Writes the static weights of the bundled variable fonts to `assets/fonts/`.

The Linux text system draws a variable font at its default weight only, so the
window ships these instances there. Run this again after a variable font changes:

    uv run --with fonttools==4.69.1 python ui/scripts/weight-instances.py
"""

from pathlib import Path

from fontTools.ttLib import TTFont
from fontTools.varLib.instancer import instantiateVariableFont

FONTS = Path(__file__).resolve().parent.parent / "assets" / "fonts"
FAMILIES = ["Jost", "JetBrainsMono", "JetBrainsMono-Italic"]
WEIGHTS = {"Medium": 500, "SemiBold": 600, "Bold": 700}


def main():
    for family in FAMILIES:
        for name, weight in WEIGHTS.items():
            # Keep the source's timestamp, so that every run writes the same bytes.
            font = TTFont(FONTS / f"{family}-Variable.ttf", recalcTimestamp=False)
            # Keep the family name that the text system matches on.
            instance = instantiateVariableFont(font, {"wght": weight}, updateFontNames=True)
            instance.save(FONTS / f"{family}-{name}.ttf")


if __name__ == "__main__":
    main()
