"""修改图标时手动运行 python assets/icons.py，正常编译只需要生成的 ICO。"""
from pathlib import Path

from PIL import Image, ImageDraw, ImageFilter, ImageOps


ROOT = Path(__file__).resolve().parent
SIZE = (1024, 1024)
SIZES = [16, 20, 24, 28, 32, 36, 40, 48, 56, 64, 96, 128, 256]


def artwork(paused, small):
    # 在高分辨率上分层，最终只缩放一次。小尺寸单独加粗符号。
    ramp = Image.new("L", (2, 2))
    ramp.putdata([0, 91, 164, 255])
    ramp = ramp.resize(SIZE, Image.Resampling.BILINEAR, box=(0.5, 0.5, 1.5, 1.5))
    palette = ("#8e9bae", "#475467", "#627083") if paused else ("#18b9ff", "#6733ee", "#2667ff")
    tile = ImageOps.colorize(ramp, *palette).convert("RGBA")
    mask = Image.new("L", SIZE)
    ImageDraw.Draw(mask).rounded_rectangle((0, 0, 1023, 1023), 254, fill=255)

    rear = Image.new("RGBA", SIZE)
    ImageDraw.Draw(rear).rounded_rectangle(
        (218, 164, 687, 783), 94, fill="#cbd5e1" if paused else "#5bffeb"
    )
    tile.alpha_composite(rear.rotate(16, center=(452, 474)))

    page = Image.new("RGBA", SIZE)
    draw = ImageDraw.Draw(page)
    draw.rounded_rectangle((354, 238, 832, 858), 97, fill="white")
    fold = "#b1bfd1" if paused else "#9fbfff"
    draw.rounded_rectangle((643, 669, 832, 858), 66, corners=(True, False, False, False), fill=fold)
    draw.polygon([(832, 669), (643, 858), (832, 858)], fill=(0, 0, 0, 0))
    if paused:
        for x in (465, 622):
            draw.rounded_rectangle((x, 360, x + 99, 638), 43, fill="#49596e")
    else:
        height = 88 if small else 70
        for y, right in [(373, 742), (540, 660)]:
            draw.rounded_rectangle((447, y, right, y + height), height // 2, fill="#315efa")
    page = page.rotate(-7, center=(593, 548))
    shadow = page.getchannel("A").filter(ImageFilter.GaussianBlur(37))
    tile.paste((19, 33, 103, 255), (0, 12, 1024, 1036), shadow.point(lambda v: v * 0.32))
    tile.alpha_composite(page)
    tile.putalpha(mask)
    return tile


def export(paused):
    large = artwork(paused, False)
    small = artwork(paused, True)
    frames = {}
    for size in SIZES:
        art = small if size <= 24 else large
        frames[size] = art.resize((size, size), Image.Resampling.LANCZOS)
    path = ROOT / ("paused.ico" if paused else "opaste.ico")
    frames[256].save(path, sizes=[f.size for f in frames.values()], append_images=list(frames.values()))
    with Image.open(path) as saved:
        assert saved.ico.sizes() == {f.size for f in frames.values()}
        for size, frame in frames.items():
            assert frame.tobytes() == saved.ico.getimage((size, size)).tobytes()
    return frames


if __name__ == "__main__":
    preview = Image.new("RGB", (440, 184), "#f5f6fa")
    ImageDraw.Draw(preview).rectangle((220, 0, 440, 184), fill="#1c2030")
    for i, icons in enumerate([export(False), export(True)]):
        for left in [0, 220]:
            for offset, size in [(16, 64), (99, 32), (149, 24), (189, 16)]:
                frame = icons[size]
                preview.paste(frame, (left + offset, 48 + i * 88 - size // 2), frame)
    out = ROOT.parent / "target"
    out.mkdir(exist_ok=True)
    preview.save(out / "opaste-icons.png")
