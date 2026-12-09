# Dig and pet art prompts

**Spoilers for Dig and pets.** These Nano Banana prompts cover selected
artwork. Browse [Dig events](assets/dig/events/) and [other bosses](assets/dig/bosses/)
for images without prompts here.

- [Boss scenes](#boss-scenes), [layers](#layers), [items](#items), [pickaxes](#pickaxes)
- [Pet files and placement](#pet-files-and-placement), [bodies and faces](#bodies-and-faces),
  [species](#species), [accessories](#accessories), [complete cards](#complete-cards)

When changing artwork, update the
[asset manifest](rust/crates/cama-app/src/dig_assets/authored_asset_manifest.json)
with each file's path, byte count and SHA-256.

## Boss scenes

Use the same dark underground setting across three 512 × 288 scenes.
For the encounter, center the boss and bring the miner in from the left.
Light a victory in gold. For a defeat, let the boss fill the frame.

Save each set in [bosses](assets/dig/bosses/) with the filename prefix below
and one of `_encounter.png`, `_victory.png` or `_defeat.png`.

### Grothak the Unbreakable (depth 25)

Filename prefix `grothak`.

**Encounter**

```text
A massive stone golem guardian blocking a narrow dirt tunnel underground, glowing amber eyes, crude rocky armor, arms crossed defiantly, a tiny miner with a pickaxe approaching from the left side, torchlight casting warm shadows on brown earthen walls, roots hanging from the ceiling, fantasy RPG boss encounter, dark earthy brown palette, digital painting, dramatic composition
```

**Victory**

```text
A crumbling stone golem falling apart into rubble in a dirt tunnel underground, rocks and dust cascading down, a victorious miner standing triumphantly with pickaxe raised overhead, golden light emanating from the golem's remains, warm torchlight on brown earthen walls, celebration, fantasy RPG victory scene, digital painting
```

**Defeat**

```text
A massive stone golem towering and slamming the ground in a dirt tunnel, dust and debris exploding outward, a small miner knocked back and tumbling away at the bottom left, rocks falling from the ceiling, the golem victorious and terrifying, dark brown palette with harsh shadows, underground, fantasy RPG defeat scene, digital painting
```

### Crystalia the Refracted (depth 50)

Filename prefix `crystalia`.

**Encounter**

```text
A tall crystalline humanoid entity made of refracting prisms and sharp geometric crystal shards, standing in a cave of teal and cyan crystal formations, light splitting into rainbow refractions, perfectly symmetrical composition, a small miner with a pickaxe visible at the left edge, underground crystal cavern with glowing geodes, fantasy RPG boss, digital painting, cool cyan palette
```

**Victory**

```text
A crystalline humanoid entity shattering into thousands of sparkling crystal fragments in a teal crystal cave, light refracting brilliantly through the falling shards, a victorious miner standing with pickaxe raised, rainbow prismatic light flooding the cavern, triumphant atmosphere, fantasy RPG victory scene, digital painting
```

**Defeat**

```text
A crystalline entity radiating blinding prismatic light beams in a crystal cave, sharp crystal shards flying outward, a small miner thrown back and shielding their eyes at the bottom left, overwhelming refracted light, the entity dominant and angular, cool teal palette with harsh white light, fantasy RPG defeat scene, digital painting
```

### Magmus Rex (depth 75)

Filename prefix `magmus`.

**Encounter**

```text
A colossal fire elemental king with a molten crown, sitting on a jagged volcanic rock throne, rivers of glowing lava flowing around the base, looking imperious and slightly annoyed, embers and sparks floating upward, a tiny miner silhouetted against the lava glow at the left, underground magma chamber, deep red and orange palette with golden highlights, fantasy RPG boss, digital painting
```

**Victory**

```text
A fire elemental king collapsing into cooling obsidian and dying embers on a volcanic throne, lava dimming to dark red, a victorious miner standing atop a rock outcrop with pickaxe raised triumphantly, golden sparks rising like fireworks, underground magma chamber, fantasy RPG victory scene, digital painting
```

**Defeat**

```text
A fire elemental king erupting with rage on a volcanic throne, lava geysers shooting upward, a small miner knocked back by a wave of fire at the bottom left, the magma chamber glowing intensely red and orange, the king towering and wreathed in flame, oppressive heat atmosphere, fantasy RPG defeat scene, digital painting
```

### The Void Warden (depth 100)

Filename prefix `void_warden`.

**Encounter**

```text
An amorphous entity of pure swirling darkness with a single glowing violet V-shaped sigil for a face, floating in an abyssal underground void, tendrils of shadow extending outward, deep purple and black palette, oppressive atmosphere of existential dread, a small miner holding a faint lantern at the left barely illuminating the darkness, fantasy RPG boss, digital painting
```

**Victory**

```text
A swirling void entity dissolving into wisps of fading purple smoke in an abyssal cavern, the darkness receding as warm golden light breaks through, a victorious miner standing with pickaxe raised and lantern blazing bright, deep purple giving way to gold, fantasy RPG victory scene, digital painting
```

**Defeat**

```text
A void entity expanding to fill the abyssal cavern with absolute darkness, tendrils of shadow engulfing everything, a small miner at the bottom left being pulled backward by shadow tendrils, their lantern flickering out, overwhelming darkness consuming the scene, deep purple and black, fantasy RPG defeat scene, digital painting
```

### Sporeling Sovereign (depth 150)

Filename prefix `sporeling`.

**Encounter**

```text
A massive collective mushroom hivemind entity, thousands of bioluminescent mushrooms of varying sizes forming a towering vaguely humanoid shape, mycelium tendrils spreading across the cave floor and walls, eerie green and cyan bioluminescent glow, spore particles floating in the air, a small miner dwarfed at the left side, underground fungal cavern, fantasy RPG, digital painting
```

**Victory**

```text
A massive mushroom hivemind entity wilting and releasing clouds of glowing spores as it collapses, bioluminescent mushrooms dimming, a victorious miner standing among falling spores with pickaxe raised, golden-green light, underground fungal cavern, fantasy RPG victory scene, digital painting
```

**Defeat**

```text
A massive mushroom hivemind expanding with toxic spore clouds filling the fungal cavern, the entity growing larger and more menacing, a small miner at the bottom left coughing and retreating through thick spore fog, eerie sickly green glow, oppressive bioluminescence, fantasy RPG defeat scene, digital painting
```

### Chronofrost (depth 200)

Filename prefix `chronofrost`.

**Encounter**

```text
A frozen time entity made of shattered ice crystals suspended in mid-explosion, clock hands and frozen water droplets floating motionless around it, crystalline blue ice cavern with massive icicles, time distortion visual effects like motion blur frozen in place, frost particles suspended in air, a small miner approaching from the left, deep blue palette, fantasy RPG boss, digital painting
```

**Victory**

```text
A frozen time entity shattering like broken glass, ice shards and clock fragments suspended then falling, time resuming as frozen particles begin to move again, a victorious miner with pickaxe raised amid a shower of melting ice crystals catching golden light, blue ice cavern, fantasy RPG victory scene, digital painting
```

**Defeat**

```text
A frozen time entity unleashing a wave of absolute zero cold freezing everything in a blue ice cavern, ice crystals racing across surfaces, a small miner at the bottom left partially frozen and being pushed back by the cold blast, time distortion effects, deep blue with white frost, fantasy RPG defeat scene, digital painting
```

### The Nameless Depth (depth 275)

Filename prefix `nameless`.

**Encounter**

```text
A near-invisible entity standing in an almost completely black void cavern, the entity is a dark mirror reflection of a miner — same shape but made of shadow and static, only faint outlines and glowing hollow eyes visible, the real miner stands at the left facing their doppelganger, existential and deeply unsettling atmosphere, near-monochrome extremely dark palette with faint white outlines, fantasy RPG, digital painting
```

**Victory**

```text
A shadow doppelganger dissolving into fading static and smoke in a pitch-black void cavern, the darkness itself retreating, a victorious miner standing alone with pickaxe raised, a single beam of warm golden light breaking through from above, the void giving way, near-monochrome with golden highlight, fantasy RPG victory scene, digital painting
```

**Defeat**

```text
A shadow doppelganger stepping forward and merging with the darkness while the real miner stumbles backward at the bottom left in a pitch-black void, the entity's hollow eyes glowing brighter as it grows, the miner's lantern dying, existential dread, near-total darkness with faint outlines, fantasy RPG defeat scene, digital painting
```

## Layers

Save 128 × 128 PNGs in [assets/dig/layers/](assets/dig/layers/). Keep each underground scene recognizable at 80 pixels.

### [dirt.png](assets/dig/layers/dirt.png)

```text
Cross-section of brown earth underground with visible roots, worms, and small rocks, a rough-hewn tunnel entrance, warm torchlight, earthy brown palette, fantasy RPG dungeon icon, square composition, simple and bold, digital painting
```

### [stone.png](assets/dig/layers/stone.png)

```text
Gray stone mine tunnel cross-section with pickaxe marks on the walls, wooden support beams, flickering torchlight, a mining cart rail on the floor, gray and brown palette, fantasy RPG dungeon icon, square composition, simple and bold, digital painting
```

### [crystal.png](assets/dig/layers/crystal.png)

```text
Glowing teal and cyan crystal cave formation, large geometric crystals jutting from walls, ethereal inner glow, sparkles, cool blue-green palette, fantasy RPG dungeon icon, square composition, simple and bold, digital painting
```

### [magma.png](assets/dig/layers/magma.png)

```text
Flowing red and orange lava in a volcanic underground cave, glowing magma river, heat shimmer, dark basalt rock walls, red and orange palette with golden highlights, fantasy RPG dungeon icon, square composition, simple and bold, digital painting
```

### [abyss.png](assets/dig/layers/abyss.png)

```text
Deep purple void with faint swirling darkness, barely visible cave walls fading into nothingness, a single faint light in the distance, oppressive atmosphere, dark purple and black palette, fantasy RPG dungeon icon, square composition, simple and bold, digital painting
```

### [fungal_depths.png](assets/dig/layers/fungal_depths.png)

```text
Bioluminescent mushrooms of various sizes glowing green and cyan in an underground cave, mycelium webbing on walls, floating spore particles, eerie green glow, fantasy RPG dungeon icon, square composition, simple and bold, digital painting
```

### [frozen_core.png](assets/dig/layers/frozen_core.png)

```text
Massive blue ice crystals and frozen cavern walls, icicles hanging from ceiling, frost covering surfaces, deep blue and white palette, cold atmosphere, fantasy RPG dungeon icon, square composition, simple and bold, digital painting
```

### [the_hollow.png](assets/dig/layers/the_hollow.png)

```text
Near-total blackness with barely perceptible cave walls, faint static-like texture, a single dim point of light, absolute void, extremely dark near-monochrome palette, fantasy RPG dungeon icon, square composition, simple and bold, digital painting
```

## Items

Save 128 × 128 PNGs in [assets/dig/items/](assets/dig/items/). Center one object against dark cave stone.

### [dynamite.png](assets/dig/items/dynamite.png)

```text
Bundle of three red dynamite sticks tied together with a lit sparking fuse, glowing orange spark, dark cave stone background, fantasy RPG item icon, square composition, bold and iconic, digital painting
```

### [hard_hat.png](assets/dig/items/hard_hat.png)

```text
Sturdy yellow mining hard hat with a headlamp glowing white, scratched and battle-worn, dark cave stone background, fantasy RPG item icon, square composition, bold and iconic, digital painting
```

### [lantern.png](assets/dig/items/lantern.png)

```text
Ornate handheld brass lantern with warm golden flame glowing inside, glass panels, hanging from a handle, dark cave stone background, fantasy RPG item icon, square composition, bold and iconic, digital painting
```

### [reinforcement.png](assets/dig/items/reinforcement.png)

```text
Wooden mining support beams forming a tunnel brace in an X pattern, sturdy timber with iron bolts, dark cave stone background, fantasy RPG item icon, square composition, bold and iconic, digital painting
```

### [torch.png](assets/dig/items/torch.png)

```text
Flaming wall torch with bright orange fire and trailing embers, wrapped cloth on a wooden handle, dark cave stone background, fantasy RPG item icon, square composition, bold and iconic, digital painting
```

### [grappling_hook.png](assets/dig/items/grappling_hook.png)

```text
Steel grappling hook with three prongs attached to coiled rope, metallic sheen, dark cave stone background, fantasy RPG item icon, square composition, bold and iconic, digital painting
```

### [sonar_pulse.png](assets/dig/items/sonar_pulse.png)

```text
Glowing cyan sonar pulse wave rings emanating outward from a small crystal device, concentric circles of light, dark cave stone background, fantasy RPG item icon, square composition, bold and iconic, digital painting
```

### [depth_charge.png](assets/dig/items/depth_charge.png)

```text
Cylindrical explosive mining charge with a pressure gauge and blinking red light, metallic casing with warning stripes, dark cave stone background, fantasy RPG item icon, square composition, bold and iconic, digital painting
```

### [void_bait.png](assets/dig/items/void_bait.png)

```text
Glowing purple orb of swirling void energy floating above a small dark pedestal, tendrils of purple mist, dark cave stone background, fantasy RPG item icon, square composition, bold and iconic, digital painting
```

## Pickaxes

Save 128 × 128 PNGs in [assets/dig/pickaxes/](assets/dig/pickaxes/). Center the pickaxe and make each upgrade easy to distinguish.

### [wooden.png](assets/dig/pickaxes/wooden.png)

```text
Simple crude wooden pickaxe with a rough wooden handle and head, basic and humble, splinters visible, dark cave stone background, fantasy RPG item icon, square composition, bold and iconic, digital painting
```

### [stone.png](assets/dig/pickaxes/stone.png)

```text
Stone pickaxe with a chipped gray stone head bound to a wooden handle with leather straps, slightly better than wooden, dark cave stone background, fantasy RPG item icon, square composition, bold and iconic, digital painting
```

### [iron.png](assets/dig/pickaxes/iron.png)

```text
Polished iron pickaxe with a gleaming silver metal head and reinforced wooden handle, professional mining tool, dark cave stone background, fantasy RPG item icon, square composition, bold and iconic, digital painting
```

### [diamond.png](assets/dig/pickaxes/diamond.png)

```text
Sparkling diamond pickaxe with a brilliant blue-white crystalline head that refracts light, ornate handle with gold trim, sparkles and light rays, dark cave stone background, fantasy RPG item icon, square composition, bold and iconic, digital painting
```

### [obsidian.png](assets/dig/pickaxes/obsidian.png)

```text
Dark obsidian pickaxe with a jet-black volcanic glass head that has faint red-orange veins of inner fire, sleek and dangerous looking, faint ember glow, dark cave stone background, fantasy RPG item icon, square composition, bold and iconic, digital painting
```

### [frostforged.png](assets/dig/pickaxes/frostforged.png)

```text
Icy blue frostforged pickaxe with a crystalline ice head covered in frost crystals, cold blue glow, frozen mist emanating from the blade, silver and blue handle, dark cave stone background, fantasy RPG item icon, square composition, bold and iconic, digital painting
```

### [void_touched.png](assets/dig/pickaxes/void_touched.png)

```text
Dark purple void-touched pickaxe with a head made of swirling void energy and shadow, purple tendrils of dark matter trailing from the blade, eldritch and otherworldly, faint purple glow, dark cave stone background, fantasy RPG item icon, square composition, bold and iconic, digital painting
```

## Pet files and placement

Pets are expressive camel–llama hybrids. The [renderer](rust/crates/cama-app/src/pet_assets.rs)
builds each card from the layers below, in order. It looks for species art,
then shared art, and can draw missing layers itself.

Save each layer as a **512 × 288 RGBA PNG**, at most 8 MiB. Keep the full
canvas transparent around the drawing. The backdrop can be opaque.

Under [components](assets/pets/components/), use
`{stage}/{layer}/{species}_{number}.png`. Use `adult` or `baby` for the stage and `any` for shared art. Number variants
`01`, `02` and so on. The pet's seed determines which variant appears.
For faces, include `happy`, `neutral` or `hungry` before the number.

| Layer | Draw | Shared art |
| --- | --- | --- |
| `backdrop` | Scenery | Color |
| `ground` | Shadows and effects at hoof level | Grayscale |
| `back` | Humps, shells or other shapes behind the body | Grayscale |
| `creature` | Whole animal with a blank face | Grayscale |
| `detail` | Markings, blankets or bags | Grayscale |
| `face` | Eyes, muzzle and mouth | Color |
| `front` | Floating objects in front of the pet | Color |

The renderer tints shared grayscale layers. Draw species files in color.
For example, `adult/creature/any_01.png` works across species, while
`adult/face/rama_happy_01.png` applies only to a happy adult Rama.

### Align the layers

Use the full card as your coordinate system. The floor is at y = 244.
The default centers all lie at x = 256. Each entry below gives **y / width**
in pixels.

| Part | Adult | Baby |
| --- | --- | --- |
| `head` | 64 / 64 | 95 / 80 |
| `body` | 184 / 160 | 190 / 140 |
| `face` | 68 / 64 | 100 / 80 |
| `headwear` | 32 / 64 | 55 / 80 |
| `neck` | 100 / 64 | 138 / 80 |
| `chest` | 115 / 64 | 149 / 80 |

If a creature differs from this layout, put a matching JSON file beside
its PNG. See [any_01.json](assets/pets/components/adult/creature/any_01.json).
Give each adjusted part a center and width, such as `"head_center": [240, 68]`
and `"head_width": 78`. The renderer derives missing positions from the head
and body. Use `face_hungry_center` and `face_hungry_width` to move just the
hungry expression. Other layers need no JSON.

## Bodies and faces

Draw a shared body in grayscale and a separate face for each mood.

```text
Cute camel-llama hybrid creature, faceless (no eyes or mouth — face is a separate layer), standing centered on a transparent background, painterly pixel-art-adjacent style, soft rounded wool, four sturdy legs, long gentle neck, round head with small ears, GRAYSCALE ONLY (neutral grays, full value range dark-to-light for palette remapping), 512x288 canvas, creature positioned with feet on an invisible floor line at 86% of canvas height. Variant hint: [stocky and fluffy / lean and elegant / extra round and woolly].
Baby variant: chibi proportions — oversized round head low on a small plump body, tiny legs, no neck.
```

```text
Only the facial features of a cute creature on a fully transparent 512x288 canvas, positioned on the generic face mount (center [256, 68], width 64 for adult; center [256, 100], width 80 for baby): two big dark round eyes with bright white highlights, small pale muzzle with two nostril dots, and
- happy: curved open smile, sparkly eyes, two soft pink blush marks
- neutral: flat little mouth, half-lidded unimpressed camelid eyes
- hungry: drooping eyelids, sad downturned mouth, one glossy tear under the left eye
Painterly pixel-art-adjacent, no head or body — features only, floating where the face belongs.
```

## Species

| Species | Layer | Distinctive features |
| --- | --- | --- |
| `dromedary_cross` | back, face | Sandy hump and long double eyelashes |
| `banana_ears` | creature | Greenish wool and curved banana ears tilted outward |
| `embergear_cama` | back, detail | Brass harness, cyan core and a short exhaust puff |
| `jopacama` | detail | Mirrored gold coin patterns in the wool |
| `pudge_cama` | detail | A gray hook barely visible in the flank wool |
| `courier_cama` | detail | Brown saddlebags with lighter flaps and a tiny flag |
| `riverglow_cama` | ground, detail | A glowing droplet and a shallow current around the hooves |
| `aegis_cama` | back | Golden shell arching over the back |
| `invoker_cama` | front | Ice blue, violet and ember orange orbs above the head |
| `crystal_cama` | detail | Ice glints and a fringe of icicles under the belly |
| `prismwool_cama` | ground, detail | Translucent facets in the fleece and rainbow glints on the ground |
| `rama` | detail, face | Red blanket with gold trim. Keep the grumpy brows even when happy. |
| `moondrift_cama` | ground, detail | Silver specks on midnight fleece and crescent hoofprints |
| `sunspun_cama` | back, detail | Pale curls in golden fleece and a soft sun halo with short rays |
| `common_cama` | Shared layers | No extra markings |

## Accessories

These prompts are visual references. The renderer draws accessories in code
before the `front` layer. It does not load accessory PNGs. Align bows and hats
to `headwear`, collars and scarves to `neck`, and charms and pins to `chest`.

```text
ONLY a [red hair bow / straw sun hat / flower crown / black top hat with red band] floating on a fully transparent 512x288 canvas, positioned on the headwear mount (center [256, 32], width 64 for adult; center [256, 55], width 80 for baby), painterly pixel-art-adjacent style, cute collectible-sticker feel. Nothing else on the canvas.
```

```text
ONLY a [leather bell collar / cozy red wool scarf with a hanging tail] floating on a fully transparent 512x288 canvas, positioned on the neck mount (center [256, 100], width 64 for adult; center [256, 138], width 80 for baby), painterly pixel-art-adjacent style, cute collectible-sticker feel. Nothing else on the canvas.
```

```text
ONLY a [small golden Aegis medallion on a cord / tiny silver Divine Rapier lapel pin] floating on a fully transparent 512x288 canvas, positioned on the chest mount (center [256, 115], width 64 for adult; center [256, 149], width 80 for baby), painterly pixel-art-adjacent style, cute collectible-sticker feel. Nothing else on the canvas.
```

## Complete cards

Save complete cards in [assets/pets](assets/pets/). The loader checks GIF
before PNG. A file named `{species}_{stage}_{mood}.png` replaces all layers
for that combination unless the pet has an evolution.

### Egg and tombstone

```text
assets/pets/egg.png — A single mysterious speckled cream egg resting in a straw nest, warm lantern glow from above, dark cozy stable background, painterly pixel-art-adjacent style, gentle vignette, 512x288. No creature visible; the egg gives no hint of what is inside.
```

```text
assets/pets/tombstone.png — A small rounded gravestone at twilight on a grassy mound, engraved area left blank/smooth (the bot writes the name), a few tiny colorful flowers at the base, moonlit dark blue sky with stars, painterly pixel-art-adjacent style, quiet and gentle rather than grim, 512x288.
```

### Altar

`/pet altar` shows `altar.png` or `altar.gif` as supplied. Use a 512 × 288
scene without names or pets. If the file is missing, the bot uses the tombstone.

```text
Discord embed card art, clear and readable at roughly 400 pixels wide, no watermark or logo, explicitly not photorealistic. A somber stone sacrificial altar in a moonlit grassy paddock, a low dark slab on rough-hewn stone legs, two or three lit candles with small warm flames, faint wisps of pale smoke, scattered tufts of wool and a single small bell on the grass beside it, a cracked egg-shaped glow hovering faintly above the slab hinting at rebirth, night sky with a large low moon, deep indigo and slate palette with warm candlelight accents, quiet and slightly ominous but not gory — no blood, no creature, no text, painterly pixel-art-adjacent style, digital painting, 16:9 landscape composition with the altar centered-low
```

### Brawl

`versus_overlay.png` replaces the default VS lettering between two pet cards.
Leave both sides transparent.

```text
ONLY a dramatic central versus emblem on a fully transparent 1024x288 canvas: a bold golden "VS" monogram at the exact center with a dark outline, over a thin diagonal energy slash running from top-center-right to bottom-center-left, a few small spark and dust particles near the emblem, everything confined to the middle fifth of the canvas, edges fully transparent, painterly pixel-art-adjacent style, fighting-game matchup-screen feel. Nothing else on the canvas.
```
