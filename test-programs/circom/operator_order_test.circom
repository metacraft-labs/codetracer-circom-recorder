pragma circom 2.0.0;

// The bit operators bind tighter than the comparisons, unlike in C, and every
// operator has an assignment form.

function early(x) {
    if (x == 0) {
        return 0;
    }
    return 7;
}

template OperatorOrder() {
    // The calculator of Circom 2.1.5 does not run a main component without inputs.
    signal input start;
    signal output masked;
    signal output combined;
    signal output compound;
    signal output rounds;
    signal output returned;

    var x = 6;
    masked <== x & 3 == 2 ? 1 : 0;
    combined <== 1 | 2 == 3 ? 1 : 0;

    var y = 100;
    y \= 7;
    y <<= 4;
    y |= 3;
    y ^= 1;
    y &= 254;
    y %= 100;
    y **= 2;
    y >>= 1;
    compound <== y;

    var n = 0;
    for (var i = 1; i < 100; i <<= 1) {
        n++;
    }
    rounds <== n;

    var r = 5;
    r = early(0);
    returned <== r + 10;
}

component main = OperatorOrder();
