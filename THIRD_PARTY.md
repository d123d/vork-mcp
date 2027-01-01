# Third-party credits

`src/shot.rs` ports the gait planner of
[blender-procedural-animation-skill](https://github.com/remi-kailli/blender-procedural-animation-skill)
(`gait_planner.py`) from NumPy and Blender to Rust and vork. Its MIT licence:

```
MIT License

Copyright (c) 2026 Rémi Carbonne / Kailli (https://kail.li/en)

Permission is hereby granted, free of charge, to any person obtaining a copy
of this software and associated documentation files (the "Software"), to deal
in the Software without restriction, including without limitation the rights
to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
copies of the Software, and to permit persons to whom the Software is
furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all
copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
SOFTWARE.

---------------------------------------------------------------------------
Scope: this MIT license covers the source code, the skills and the
documentation of this repository. It does NOT cover the graphic and brand
assets: the Octet character (design, name, reference images), the Kailli name
and logo, the Lolo, Capi and Tuki characters (design, names) and their
episodes, the fictional Noir Braise brand and its logo, the films, renders and
frames in media/, and the voice recordings.
These remain the exclusive property of Rémi Carbonne / Kailli, all rights
reserved. Contact: remi@kail.li
```

Rewritten from the idea, without copied code:

| Here | Idea from | Licence |
|---|---|---|
| `vork_audit` | `blender_scene_audit.py` (remi-kailli), `scene_audit.py` ([digitalkeed/blender-agent-skills](https://github.com/digitalkeed/blender-agent-skills)), `inspect_blender_scene.py` ([Newzil-git/3DWorldBuilding.skill](https://github.com/Newzil-git/3DWorldBuilding.skill)) | MIT |
| `vork_motion` | `motion_path.py`, `locomotion_probes.py`, `ballistic_body.py` (remi-kailli) | MIT |
| `vork_photo_camera`, `vork_compare` | `solve_scene.py`, `measure.py`, `compare.py` ([TiElixir/blender-anything](https://github.com/TiElixir/blender-anything)) | MIT |
| `vork_camera_move`, `vork_light_rig` | shot and light recipes in [HoldMyBeer-gg/blenderwright](https://github.com/HoldMyBeer-gg/blenderwright) and [arjun988/blender-skills](https://github.com/arjun988/blender-skills) | MIT |
