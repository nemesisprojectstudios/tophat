# Your own textures (experimental)

Tophat can show your own pictures in place of Roblox's textures. This is new and
has only been tried on a test machine, so expect rough edges. It is off by
default and costs nothing while it is off.

It only works on graphics cards without ETC2 support, because it is part of
Tophat's texture conversion with Vulkan. That covers NVIDIA and many AMD cards. The log says
`Decoding ETC2 textures on the GPU` if yours is one of them.

## Replacing a texture

1. Open **Tophat settings → Look** and turn on **Save textures**.
2. Start Roblox and go to where the texture is visible, then close Roblox. The
   pictures are in `~/.config/Tophat/textures/saved`. Turn **Save textures** off
   again: it uses more video memory and slows loading down.
3. Copy the picture you want to change into `~/.config/Tophat/textures`, edit it
   there, and **keep its name**. The name is how Tophat finds the texture:
   `<hash>_<width>x<height>.png`.
4. Turn on **Replace textures** and start Roblox.

The log says how many replacements were found, and names files it cannot use.
Texture packs for Nightcap use the same names.

## Limits

- A replacement is shown at the original's size. A larger picture is scaled down.
- Roblox often loads a small version of a texture first, which has another name.
  Replace the saved sizes you can see.
- If Roblox changes a texture, its name changes too.
- Every texture of a replaced size is checked while it loads and is kept
  uncompressed, which takes four times its usual video memory. Many replacements
  of common sizes can make loading stutter.
- Everything here only changes what you see. Other players do not see it.
