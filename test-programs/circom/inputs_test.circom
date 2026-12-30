pragma circom 2.0.0;

// A correct circuit that no assignment of zeros satisfies: `quotient * d === n`
// holds, and `d` has an inverse.

template Dot(N) {
    signal input a[N];
    signal input b[N];
    signal output out;
    signal products[N];

    var acc = 0;
    for (var i = 0; i < N; i++) {
        products[i] <== a[i] * b[i];
        acc += products[i];
    }
    out <== acc;
}

template Inputs(N) {
    signal input a[N];
    signal input b[N];
    signal input d;
    signal output quotient;
    signal inverse;

    inverse <-- d != 0 ? 1 / d : 0;
    inverse * d === 1;

    component dot = Dot(N);
    dot.a <== a;
    for (var i = 0; i < N; i++) {
        dot.b[i] <== b[i];
    }
    quotient <== dot.out * inverse;
}

component main {public [d]} = Inputs(1 + 2);
