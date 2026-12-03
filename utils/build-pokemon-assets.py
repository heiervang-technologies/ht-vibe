#!/usr/bin/env python3
"""Build the sprite atlas and cry files that pokemon_grass.wgsl and
pokemon-click-cry.py expect, from a local pokeemerald-expansion checkout.

The assets are not in this repository (they are Nintendo/Game Freak art and
audio). This script regenerates them from a decomp tree you already have:

    utils/build-pokemon-assets.py --source ~/src/pokeemerald-expansion

Output (default ~/.config/vibe/assets):
    pokemon_walk_atlas.png   12 cols x 38 rows of 32x32 frames
    cries/<pokedex>.ogg      one cry per species in the atlas

Atlas columns per row: down 0-2, left 3-5, right 6-8, up 9-11 (see
shaders/POKEMON_GRASS_SPEC.md). The expansion's follower sprites have two
frames per direction (down, up, left), so each direction is laid out as
[step0, step1, step0] and "right" is the mirrored "left".

Requires Pillow, and ffmpeg for the cries.
"""

import argparse
import shutil
import subprocess
import sys
from pathlib import Path

from PIL import Image, ImageOps

# Atlas row -> (decomp species folder / cry name, pokedex number).
# Order must match the row numbers used in shaders/pokemon_grass.wgsl and
# ATLAS_TO_POKEDEX in utils/pokemon-click-cry.py.
SPECIES = [
    ("bulbasaur", 1), ("ivysaur", 2), ("venusaur", 3),
    ("oddish", 43), ("gloom", 44), ("vileplume", 45),
    ("bellsprout", 69), ("weepinbell", 70), ("victreebel", 71),
    ("chikorita", 152), ("bayleef", 153), ("meganium", 154),
    ("hoppip", 187), ("skiploom", 188), ("jumpluff", 189),
    ("treecko", 252), ("grovyle", 253), ("sceptile", 254),
    ("lotad", 270), ("seedot", 273), ("roselia", 315), ("cacnea", 331),
    ("turtwig", 387), ("grotle", 388), ("torterra", 389), ("leafeon", 470),
    # Flyers (rows 26-32)
    ("pidgeot", 18), ("crobat", 169), ("togetic", 176), ("murkrow", 198),
    ("swellow", 277), ("latias", 380), ("latios", 381),
    # Mythicals (rows 33-37)
    ("mew", 151), ("celebi", 251), ("jirachi", 385), ("darkrai", 491),
    ("shaymin", 492),
]
CRY_NAME_OVERRIDES = {"shaymin": "shaymin_land"}
FRAME = 32


def frames(sheet: Image.Image) -> dict[str, list[Image.Image]]:
    """Split a follower sheet into down/up/left step frames."""
    if sheet.height != FRAME or sheet.width < 6 * FRAME:
        raise ValueError(f"unexpected follower sheet size {sheet.size}")
    cut = [sheet.crop((i * FRAME, 0, (i + 1) * FRAME, FRAME)) for i in range(6)]
    return {"down": cut[0:2], "up": cut[2:4], "left": cut[4:6]}


def load_sheet(path: Path) -> Image.Image:
    img = Image.open(path)
    if img.mode == "P":
        # Palette index 0 is the transparent colour in GBA sprites.
        img.info["transparency"] = 0
    return img.convert("RGBA")


def build_atlas(source: Path, out: Path) -> None:
    atlas = Image.new("RGBA", (12 * FRAME, len(SPECIES) * FRAME), (0, 0, 0, 0))
    for row, (name, _) in enumerate(SPECIES):
        f = frames(load_sheet(source / "graphics/pokemon" / name / "overworld.png"))
        right = [ImageOps.mirror(im) for im in f["left"]]
        cols = []
        for steps in (f["down"], f["left"], right, f["up"]):
            cols += [steps[0], steps[1], steps[0]]
        for col, im in enumerate(cols):
            atlas.paste(im, (col * FRAME, row * FRAME))
    out.parent.mkdir(parents=True, exist_ok=True)
    atlas.save(out)
    print(f"atlas: {out} {atlas.size}")


def build_cries(source: Path, out_dir: Path) -> None:
    ffmpeg = shutil.which("ffmpeg")
    if not ffmpeg:
        sys.exit("ffmpeg not found; needed to encode cries")
    out_dir.mkdir(parents=True, exist_ok=True)
    cries = source / "sound/direct_sound_samples/cries"
    for name, dex in SPECIES:
        wav = cries / f"{CRY_NAME_OVERRIDES.get(name, name)}.wav"
        dst = out_dir / f"{dex}.ogg"
        subprocess.run(
            [ffmpeg, "-loglevel", "error", "-y", "-i", str(wav),
             "-ar", "44100", "-c:a", "libvorbis", "-q:a", "5", str(dst)],
            check=True,
        )
    print(f"cries: {out_dir} ({len(SPECIES)} files)")


def main() -> None:
    p = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    p.add_argument("--source", type=Path, required=True,
                   help="pokeemerald-expansion checkout")
    p.add_argument("--out", type=Path, default=Path.home() / ".config/vibe/assets")
    p.add_argument("--no-cries", action="store_true")
    a = p.parse_args()
    build_atlas(a.source, a.out / "pokemon_walk_atlas.png")
    if not a.no_cries:
        build_cries(a.source, a.out / "cries")


if __name__ == "__main__":
    main()
