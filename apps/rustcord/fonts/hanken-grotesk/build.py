"""Builds RustCord's built-in font from Hanken Grotesk (SIL Open Font License, OFL.txt).

    pip install fonttools
    python build.py <folder with HankenGrotesk[wght].ttf and HankenGrotesk-Italic[wght].ttf>

The variable fonts come from https://github.com/google/fonts/tree/main/ofl/hankengrotesk.
Each weight RustCord uses becomes a file of its own, scaled and spaced so that text takes
the room it takes in gg sans, Discord's font: RustCord's layout stays the same whichever
of the two is drawn.
"""
import sys
from pathlib import Path

from fontTools.pens.boundsPen import BoundsPen
from fontTools.ttLib import TTFont
from fontTools.ttLib.scaleUpem import scale_upem
from fontTools.varLib import instancer

# Name: weight, italic, the mean width of SAMPLE's characters in em.
FACES = {
    "Regular": (400, False, 0.43527),
    "Medium": (500, False, 0.44061),
    "SemiBold": (600, False, 0.44587),
    "Bold": (700, False, 0.45303),
    "Italic": (400, True, 0.43625),
    "BoldItalic": (700, True, 0.46542),
}
X_HEIGHT = 0.47
ASCENT, DESCENT, WIN_ASCENT, WIN_DESCENT = 1.018, -0.316, 1.110, 0.230
SAMPLE = (
    "the quick brown fox jumps over a lazy dog and then we all went back to the server to see who had been online that day "
    "Hey does anyone know when the next update comes out I think it is on Friday at 5:30 PM Settings Voice Messages Friends 0123456789"
)


def mean_width(font):
    cmap, widths = font.getBestCmap(), font["hmtx"]
    return sum(widths[cmap[ord(c)]][0] for c in SAMPLE) / len(SAMPLE) / font["head"].unitsPerEm


def x_height(font):
    glyphs = font.getGlyphSet()
    pen = BoundsPen(glyphs)
    glyphs[font.getBestCmap()[ord("x")]].draw(pen)
    return pen.bounds[3] / font["head"].unitsPerEm


def set_names(font, face, weight, italic):
    names, full = font["name"], f"Hanken Grotesk {face}"
    names.names = [n for n in names.names if n.nameID in (0, 8, 9, 11, 12, 13, 14)]
    version = "Version 3.013; scaled and spaced for RustCord"
    for name_id, text in {1: full, 2: "Regular", 3: f"RustCord;{full}", 4: full, 5: version, 6: f"HankenGrotesk-{face}", 16: "Hanken Grotesk", 17: face}.items():
        names.setName(text, name_id, 3, 1, 0x409)
    os2 = font["OS/2"]
    os2.usWeightClass = weight
    # Bits: 0 italic, 5 bold, 6 regular, 7 use the typographic line metrics.
    os2.fsSelection = 1 << 7 | (1 if italic else 0) | (1 << 5 if weight == 700 else 0) | (1 << 6 if face == "Regular" else 0)
    font["head"].macStyle = (1 if weight == 700 else 0) | (2 if italic else 0)


def build(source, face):
    weight, italic, width = FACES[face]
    font = TTFont(source / ("HankenGrotesk-Italic[wght].ttf" if italic else "HankenGrotesk[wght].ttf"))
    font = instancer.instantiateVariableFont(font, {"wght": weight})
    em = font["head"].unitsPerEm
    scale_upem(font, round(em * X_HEIGHT / x_height(font)))
    font["head"].unitsPerEm = em
    spacing = round((width - mean_width(font)) * em)
    widths = font["hmtx"]
    for glyph, (advance, left) in list(widths.metrics.items()):
        if advance:
            widths[glyph] = (advance + spacing, left)
    hhea, os2 = font["hhea"], font["OS/2"]
    hhea.ascent = os2.sTypoAscender = round(ASCENT * em)
    hhea.descent = os2.sTypoDescender = round(DESCENT * em)
    hhea.lineGap = os2.sTypoLineGap = 0
    os2.usWinAscent, os2.usWinDescent = round(WIN_ASCENT * em), round(WIN_DESCENT * em)
    if "STAT" in font:
        del font["STAT"]
    set_names(font, face, weight, italic)
    font.save(Path(__file__).parent / f"HankenGrotesk-{face}.ttf")
    print(f"{face}: spacing {spacing}/{em} em, x-height {x_height(font):.3f}, mean width {mean_width(font):.5f}")


for name in FACES:
    build(Path(sys.argv[1]), name)
