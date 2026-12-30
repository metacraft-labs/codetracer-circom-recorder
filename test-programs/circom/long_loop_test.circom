pragma circom 2.0.0;

// A loop with more than 10,000 rounds, and an assertion in a template.

template LongLoop() {
    // The calculator of Circom 2.1.5 does not run a main component without inputs.
    signal input start;
    signal output rounds;

    var n = 0;
    while (n < 10050) {
        n++;
    }
    assert(n == 10050);
    rounds <== n;
}

component main = LongLoop();
