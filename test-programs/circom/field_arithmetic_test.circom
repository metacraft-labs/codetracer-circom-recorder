pragma circom 2.0.0;

// Field-arithmetic wraparound exercise: walks `(a + b) % p` over a
// pair of `var` values pre-positioned near a chosen modulus boundary
// so the sum overflows past `p` and the `%` reduction lands on a
// canonical small-magnitude representative.
//
// It also walks `(b - a) % p` where `b - a` lies below zero.  A circuit
// has no negative numbers: the operand of `%` is the field element
// `prime - 999_653`, with `prime` the bn128 field prime
// `21888242871839275222246405745257275088548364400416034343698204186575808495617`,
// so the result is 605_289 and not the 350 of signed arithmetic.
// Closes the M12 deferred coverage gap for such reductions on `var`s.
//
// Computation:
//   p          = 1_000_003           (chosen prime, fits in i64)
//   a          = p - 100             = 999_903
//   b          = 250
//   sum_raw    = a + b                = 1_000_153
//   sum_mod    = (a + b) % p          = 150
//   diff_raw   = b - a                = prime - 999_653
//   diff_mod   = ((b - a) % p + p) % p = (prime - 999_653) % 1_000_003
//              = 605_289
template FieldArithmetic() {
    signal output sum_out;
    signal output diff_out;

    var p = 1000003;
    var a = p - 100;
    var b = 250;

    var sum_mod = (a + b) % p;
    var diff_mod = ((b - a) % p + p) % p;

    sum_out  <== sum_mod;
    diff_out <== diff_mod;
}

component main = FieldArithmetic();
