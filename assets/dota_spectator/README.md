# Dota spectator map

The [renderer](../../rust/crates/cama-runtime/src/dota_spectator_map.rs)
uses a local [7.40 minimap](map-7.40.png). The terrain is static. Only
overlaid markers can report match state. Check terrain and marker alignment
when updating the map.

## Source and license

[DotaMap.tsx](https://github.com/odota/web/blob/1b7ce1ca467403ed6d0ca871e7802924d91a31f5/src/components/DotaMap/DotaMap.tsx)
selects [OpenDota's original JPEG](https://github.com/odota/web/blob/1b7ce1ca467403ed6d0ca871e7802924d91a31f5/public/assets/images/dota2/map/detailed_740.jpg).
GdkPixbuf scaled the full square to 640 × 640 with bilinear filtering and
saved it as PNG.

| File | SHA-256 |
| --- | --- |
| Original JPEG | `0cf2d0f886f4c007da2cd8cbe1a18d6ea3835d296db3d54cc9e74e14688e8237` |
| Bundled PNG | `8eebb1cd0b2519b8147487cd72cd481e0a3c503ac12725aae10b9c0893d4922f` |

The [OpenDota MIT license](OPENDOTA-LICENSE.txt) covers its source code.
Valve retains ownership of Dota 2 artwork.

## Coordinates

OpenDota's [gameCoordToUV](https://github.com/odota/web/blob/1b7ce1ca467403ed6d0ca871e7802924d91a31f5/src/utility.tsx)
uses 128-unit cells and flips the vertical axis. With the Source 2 origin
at cell 128, the normalized image coordinates are

```text
u = (world_x / 128 + 64) / 127
v = (63 - world_y / 128) / 127
```

The renderer skips positions outside the map (−8192 through +8064 on each axis).

## Buildings

Live coordinates take precedence. League feeds can supply only tower and
barracks status bits. In that case the renderer uses approximate positions
and marks known losses with a cross. The league feed has no Ancient status
bit, so its Ancient icons are landmarks.

For lane buildings, [BuildingMap.tsx](https://github.com/odota/web/blob/1b7ce1ca467403ed6d0ca871e7802924d91a31f5/src/components/Match/BuildingMap/BuildingMap.tsx)
uses [buildingData733.ts](https://github.com/odota/web/blob/1b7ce1ca467403ed6d0ca871e7802924d91a31f5/src/components/Match/BuildingMap/buildingData733.ts)
for 7.40. The source gives top-left percentages on a 300 px map.
To center markers, add half a sprite to each normalized axis (8/300 for
towers, 6/300 for barracks), then invert the projection above.

The upstream tier 4 positions fell near the outer wall on this terrain.
Cama instead uses these manually aligned centers, in pixels from the
bundled image's top left.

| Team | Ancient | Upper tier 4 | Lower tier 4 |
| --- | --- | --- | --- |
| Radiant | (82, 526) | (99, 501) | (124, 525) |
| Dire | (546, 112) | (514, 117) | (538, 141) |
