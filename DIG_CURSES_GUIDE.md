# Dig event curses

Your dig result shows the active penalty and how many digs remain. A new
event curse replaces the previous one. Where two penalties appear below,
the first follows a failed risky choice and the second a failed desperate
choice. JC means Jopacoin.

The table shows starting penalties before other effects. The
[event catalog](rust/crates/cama-app/src/dig_event_catalog.json) gives base
values. [Event resolution](rust/crates/cama-app/src/dig_loot.rs) adds two
digs and multiplies penalties by 1.5. Whole units round to the nearest
integer, with ties going to the even integer. The [game limits](rust/crates/cama-app/src/dig_event_threats.rs)
cap extra cave-in risk at 10 percentage points and extra cooldown at 25%.

| Curse | Digs | Penalty per dig | Curse ID |
| --- | ---: | --- | --- |
| Abyssal Lien | 5 | 6 less JC | `hex_abyssal_fishing` |
| Blackblooded Mark | 6 | 6 or 9 fewer blocks | `hex_kurgal_summons` |
| Borrowed Time | 5 | 25% longer cooldown | `clockwork_toll_curse` |
| Bottled Curse | 6 | 12 less JC | `hex_damned_bottle` |
| Chestbite Hex | 5 | 4 less JC | `hex_cursed_chest` |
| Clinging Dark | 5 | 15 extra light | `hex_things_in_the_dark` |
| Compound Spores | 5 | +10 percentage points of cave-in risk | `spore_debt_curse` |
| Counted Breaths | 5 | 15 or 22 extra light | `hex_necro_s2` |
| Court Disfavor | 6 | 6 fewer blocks | `hex_hollow_court_audience` |
| Crimson Stain | 5 | 4 less JC | `hex_crimson_drizzle` |
| Dragon's Notice | 5 | 4 or 6 less JC | `hex_bolas_s1` |
| False Route | 8 | 3 fewer blocks, 30 extra light | `hex_false_route` |
| Fel Chill | 5 | 15 extra light | `hex_mossfire_echo` |
| Mirror-Pull | 5 | 3 fewer blocks | `hex_mirror_tunnel` |
| Named in the Book | 5 | 4 fewer blocks | `hex_mages_archive` |
| Rearranged Mind | 6 | 4 fewer blocks | `hex_whispering_walls_extended` |
| Resonant Hands | 6 | 2 fewer blocks | `hex_resonant_hands` |
| Salt-Glyph Bind | 5 | 3 fewer blocks | `hex_glyph_pulse` |
| Salted Shadow | 5 | 18 extra light | `hex_salted_shadow` |
| Sanguine Drain | 5 | 4 fewer blocks | `hex_sanguine_pact` |
| Shrine-Hex | 6 | 8 less JC | `hex_hex_cursed_shrine` |
| Siren-Debt | 6 | 27 extra light | `hex_sirens_hollow` |
| Stolen Voice | 7 | 27 extra light, 3 less JC | `hex_stolen_voice` |
| The Eye's Attention | 6 | 38 or 57 extra light | `hex_the_eye_opens` |
| The Mother's Mark | 5 | 21 extra light | `hex_the_mothers_mark` |
| The Necromancer's Note | 6 | 8 or 12 less JC | `hex_necro_s5` |
| Thin-Air Curse | 5 | 3 or 4 fewer blocks | `hex_necro_s1` |
| Undermining Acid | 6 | 12 or 18 less JC | `hex_branns_potion` |
| Vaal Corruption | 6 | 8 or 12 less JC | `hex_vaal_side_area` |
| Void Tithe | 5 | 3 fewer blocks | `hex_void_whispers` |
| Voidstare | 5 | 21 or 32 extra light | `hex_enderman_stare` |
| Whispering Debt | 5 | 6 less JC | `hex_whispering_token` |
| Wrong-Name Hex | 5 | 4 or 6 fewer blocks | `hex_necro_s4` |
