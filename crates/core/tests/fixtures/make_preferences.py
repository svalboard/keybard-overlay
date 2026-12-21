"""Writes python-preferences.json with the Python Overlay's own HostState, for the Rust
interchange tests (tests/state.rs). Run with the reference keybard_host folder:

    python make_preferences.py <companion/overlay-host> <out.json>
"""
import copy
import sys
from pathlib import Path
from unittest import mock

sys.path.insert(0, sys.argv[1])
from keybard_host import state as s  # noqa: E402

out = Path(sys.argv[2])
if out.exists(): out.unlink()
st = s.HostState(out)
cfg = copy.deepcopy(s.DEFAULTS)
cfg['appearance'].update(fillAlpha=12.5, width=0.25, fill='#ABCDEF')
cfg.update(manualDefault=0x80000002, scale=80, layoutId='german', hands='Left', capitalAlphas=True)
st.configure(cfg, 0)
st.remembered = {'serial': 'sval:E4000000000000A1', 'uid': '42', 'name': 'Svalboard ' + chr(0x2192) + ' ' + chr(0xe9) + ' "q" ' + chr(92) + ' ' + chr(0x1F600) + chr(0x7f)}
st.pinned = 'sval:E465' + chr(0xe9)
clock = iter(range(1, 1000))
with mock.patch.object(s.time, 'time', side_effect=lambda: 1762700000 + next(clock) / 8):
    for uid in range(17):
        st.set_pointing_look({'uid': str(100 + uid), 'left': 'red', 'gloss': 0.00001, 'sparkle': 1})
    st.set_pointing_look({'uid': '105', 'right': 'pearl_blue'})
    st.set_board_ball('sval:B', 'right', 'black')
    st.set_board_ball('sval:A', 'left', 'pearl_white')
    st.set_board_ball('sval:B', 'left', 'silver')
st.save()

# What the Python app writes after loading that file (loading puts each board's balls in
# left, right, at order).
again = s.HostState(out)
again.path = out.with_name(out.stem + '-resaved.json')
again.save()
