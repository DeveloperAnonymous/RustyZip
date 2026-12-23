"""Usage: python scripts/tabular_digits.py <font.ttf>...

Makes the tabular digits of each font its normal ones. They all have the same width, so a number
that counts up stays in its place. Other programs turn them on as the font feature "tnum", but egui
has no switch for that.
"""

import sys

from fontTools.ttLib import TTFont

DIGITS = range(ord("0"), ord("9") + 1)


def tabular_glyphs(font):
    table = font["GSUB"].table
    lookups = {
        index
        for record in table.FeatureList.FeatureRecord
        if record.FeatureTag == "tnum"
        for index in record.Feature.LookupListIndex
    }

    return {
        normal: tabular
        for index in lookups
        for subtable in table.LookupList.Lookup[index].SubTable
        for normal, tabular in subtable.mapping.items()
    }


def make_digits_tabular(path):
    font = TTFont(path, recalcTimestamp=False)
    glyphs = tabular_glyphs(font)

    for subtable in font["cmap"].tables:
        digits = {digit: glyphs[subtable.cmap[digit]] for digit in DIGITS}
        subtable.cmap = {**subtable.cmap, **digits}

    font.save(path)


for font_path in sys.argv[1:]:
    make_digits_tabular(font_path)
