pragma circom 2.0.0;

// Failed `===` assertion: the witness calculator reports Assert Failed.
// The recorder must keep the steps recorded up to the failure, surface
// the calculator's error text, and exit with a status other than 0.
template FailAssert() {
    signal input x;
    signal output out;

    out <== x + 1;
    out === 2;
}

component main = FailAssert();
