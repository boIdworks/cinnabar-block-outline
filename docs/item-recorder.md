# Item Recorder

A debug tool for people who make behaviour packs. It watches the packets between you and a server
and writes how items behave to Cinnabar's `client.log`, so that you can measure an item and copy it.

It changes no packet and sends nothing to the server. It does not record chat, menus or player
names. Other players near you do appear, by the number the server gives them, with their position
and view direction, so read a recording before you share it.

## Using it

1. Build and install it with `python scripts\build-recorder.py`, then switch it on in **Settings →
   Mods**. Cinnabar runs one packet mod at a time: switch Hive Auto CS off first.
2. Join a server. After about ten seconds the chat says `[Item Recorder] ON` (only you see it).
3. Use the items. Each throw, push and effect is confirmed in chat, for example
   `Fireball 1 saved: flew 12.3 blocks, you lost 3.0 health, 4 blocks changed.`
4. Collect the lines from every `client*.log` into one file:

   ```powershell
   python scripts\build-recorder.py --recording my-recording.txt
   ```

## What is recorded

`t` counts your own movement packets, one per game tick (20 a second). Positions of players are at
eye height, view directions are pitch then yaw in degrees, and speeds are in blocks per tick.

| Line | Meaning |
| --- | --- |
| `flight items` | The item IDs the server uses for the thrown items. |
| `flight item`, `flight hit` | You used, or hit someone with, an item that is not one of the game's own. |
| `flight holds` | One of the server's own items in your inventory, with the first bytes of its data. |
| `flight <id> t=.. spawn` | A pearl, fireball or wind charge appeared; followed by your last inputs. |
| `flight <id> t=.. delta` / `absolute` | Where it was that tick. |
| `flight <id> (me) .. motion=` | The server pushed you, with your inputs and the players nearby. |
| `flight health`, `flight armor` | Your health changed; what you wear. |
| `flight block` | A block changed near a flight: what it was and what it is now. |
| `flight effect`, `flight sound`, `flight particle` | Effects on you, and sounds and particles nearby. |
| `flight unreadable packet` | A packet the recorder could not read, noted once per kind. |

Ender pearls, fireballs (fire charges) and wind charges are followed in flight. Any item whose name
does not start with `minecraft:` is recorded when you use it, together with what appears around you.

## Limits

- It is built for Bedrock protocol 1.26.60. After a game update some packets may be unreadable.
- Vanilla items other than the three above are not recorded when used, but the pushes and effects
  they cause are.
