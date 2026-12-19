# Known textures

<!-- Written by tools/textures.py from textures.json: edit that file, then run the tool. -->

World textures someone found and checked by hand, for
[`texture.replace`](reference.md) and F9 `tex replace`. Use the hash: it stays
the same when a game update renumbers the `path:index` ids. `tex name <hash>`
in the F9 console shows a hash's id in your game.

Only a few texture names are known. For a model's name, look the object up in
a public viewer such as [HexM](https://hexm.net): a model's textures sit in a
dictionary named after the model.

To add a texture, find it with `tex pick`, replace it to be sure, then add one
entry to `textures.json` and run `python tools/textures.py`. Add only what you
checked: no pictures, no thumbnails, no lists copied out of game files. Give a
name only when it is proven (it hashes to the hash); otherwise leave it out.

| Hash | What | Name | Model | LOD | Where | Size | Tested | Notes |
|---|---|---|---|---|---|---|---|---|
| `0xb0e662fa42a9fb79` | Sweet Taylor Farms billboard, the board's art |  | `lo_afm_04_bbd_04` | near | -3502.8, 3628.8, 33.1 | 2048 × 1024 | yes | Replaced and cleared on VODKA and Jaxe. Far textures: `0xcee990e59792393b`, `0x256058dd5c6db877`. |
| `0xcee990e59792393b` | Sweet Taylor Farms billboard seen from far away |  |  | far | -3502.8, 3628.8, 33.1 |  | no | The whole sign is in this one texture, so a picture covers posts and frame too. |
| `0x256058dd5c6db877` | Farm area seen from very far away (atlas) |  |  | very far | -3502.8, 3628.8, 33.1 |  | no | An atlas: the billboard is only a small part of it. A whole replace changes more than the sign. |
| `0x1f4b3c8e10609e14` | Sweet Taylor Farms roadside sign |  | `lo_afm_04_sweettaylor_farm_sign_01` | near | -3548, 3637, 30 | 1024 × 512 | yes | Found with tex pick and replaced. Far textures: `0xde8280a4cfe127ac`, `0x4d8213b96e44c783`. |
| `0xde8280a4cfe127ac` | Sweet Taylor Farms roadside sign seen from far away (atlas) |  |  | far | -3548, 3637, 30 | 128 × 128 | no | The sign is a part of it: about 1.6 to 78 % across, 4.7 to 51 % down. |
| `0x4d8213b96e44c783` | Farm area seen from very far away (atlas) |  |  | very far | -3548, 3637, 30 | 512 × 512 | no | An atlas: the sign is about 9 by 14 texels of it, near 57 % across and 74 % down, turned 90 degrees (not certain). |
| `0x39a1bf4223902dc0` | A wrecked car's dashboard gauges | `vit_decades_90s_10s_set_1` |  | near | -3533.6, 3059.6, 2.8 |  | yes | Replaced by name: the picture showed on the gauges. |
| `0x59932052cc65cbee` | A 4 by 4 mask texture (not a picture you see) | `blank_mb` |  | near |  | 4 × 4 | no | Resolves by name; a replace shows nothing, as it is a mask. |
| `0x5d7a3a87cc19967d` | The game's stand-in for a texture slot with nothing in it | `givemechecker` |  | near |  |  | no | Useful to check the name hash; not a world texture to replace. |
| `0xa1f1b1a5c30159fc` | A billboard |  | `nb_lel_05_bbd_03b` | near |  |  | no | Found with tex pick; not replaced yet. |
