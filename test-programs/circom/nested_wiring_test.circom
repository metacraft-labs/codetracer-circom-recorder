pragma circom 2.1.0;

// Components wired inside loops, arrays passed whole, and a variable that is
// shadowed in an inner block.

template Sum(N) {
    signal input in[N];
    signal output out;

    var acc = 0;
    for (var i = 0; i < N; i++) {
        acc += in[i];
    }
    out <== acc;
}

template Split() {
    signal input in;
    signal output low;
    signal output high;

    low <-- in % 16;
    high <-- in \ 16;
    low + 16 * high === in;
}

template Flag() {
    signal input a;
    signal output out;

    out <== a;
    out * (out - 1) === 0;
}

template NestedWiring() {
    // The calculator of Circom 2.1.5 does not run a main component without inputs.
    signal input start;
    signal output total;
    signal output low;
    signal output high;
    signal output shadow;
    signal output out;

    component rows[3];
    signal row_sums[3];
    for (var i = 0; i < 3; i++) {
        rows[i] = Sum(2);
        rows[i].in[0] <== 10 * i;
        rows[i].in[1] <== i + 1;
        row_sums[i] <== rows[i].out;
    }
    total <== Sum(3)(row_sums);

    (low, high) <== Split()(in <== 171);

    var v = 1;
    if (v == 1) {
        var v = 50;
        v = v + 1;
    }
    shadow <== v;

    component flag = Flag();
    flag.a <== 1;
    // Named like the flag's output, but not a flag.
    out <== flag.out + 41;
}

component main = NestedWiring();
