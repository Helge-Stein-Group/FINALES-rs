"""An example PerQueue task for perqueue_bridge.py.

A PerQueue task is a file with a `main` that takes keyword arguments and
returns `(success, data)`. The bridge passes the parameters of the FINALES
request as the arguments, and posts `data` as the result.

This one stands in for a structure relaxation: it makes up an energy from
the composition so that the example runs anywhere. Put your calculator in
its place.
"""

import hashlib


def main(composition="", steps=200, **kwargs):
    if not composition:
        return False, {}
    # A number that depends on the composition and on nothing else.
    seed = int.from_bytes(hashlib.sha256(composition.encode()).digest()[:4], "big") / 2**32
    steps_run = min(int(steps), 40 + int(seed * 160))
    return True, {
        "composition": composition,
        "formation_energy_eV_per_atom": round(-0.05 - 0.6 * seed, 4),
        "converged": steps_run < int(steps),
        "steps_run": steps_run,
    }
