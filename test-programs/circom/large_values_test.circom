pragma circom 2.0.0;

// Values outside 64 bits, and operators whose result depends on the prime
// field: a difference below zero, a division that is not a whole number, and
// comparisons and shifts of such values.

function half(x) {
    return x / 2;
}

template Cube() {
    signal input x;
    signal output y;
    signal square;

    square <== x * x;
    y <== square * x;
}

template LargeValues() {
    // The calculator of Circom 2.1.5 does not run a main component without inputs.
    signal input start;
    signal output below_zero;
    signal output third;
    signal output literal;
    signal output cubed;
    signal output is_negative;
    signal output shifted;
    signal output shifted_back;
    signal output power;
    signal output remainder;
    signal output from_function;
    signal output hex;

    var three = 3;
    var difference = three - 5;
    below_zero <== difference;
    third <== 1 / three;
    literal <== 123456789012345678901234567890;

    component cube = Cube();
    cube.x <== 9999999967;
    cubed <== cube.y;

    is_negative <== difference < 0 ? 1 : 0;
    var wide = 5 << 100;
    shifted <== wide;
    shifted_back <== wide >> 99;
    power <== three ** 100;
    remainder <== difference % 1000;
    from_function <== half(7);
    hex <== 0xffffffffffffffffffff;
}

component main = LargeValues();
