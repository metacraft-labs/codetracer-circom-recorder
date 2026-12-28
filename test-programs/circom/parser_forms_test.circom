pragma circom 2.0.0;

// Parser forms the evaluator must accept:
//   * `signal input a[3];`
//   * `signal output {tag} tagged <== ...;`
//   * several signals in one declaration, including a shared assignment
//   * `**` stronger than `*` and left-associative, matching the
//     compiler grammar (`Expression3` in lang.lalrpop)
//
// Computation with default inputs a = [0, 0, 0]:
//   sum = 0
//   tagged = 0
//   prod = 2 * 3 ** 2 = 18
//   powed = 2 ** 3 ** 2 = (2 ** 3) ** 2 = 64
//   out = 16
template ParserForms() {
    signal input a[3];
    signal output {bit} tagged <== 0;
    signal output prod <== 2 * 3 ** 2;
    signal output powed <== 2 ** 3 ** 2;
    signal output out <== 16;
    signal x, y;
    signal output sum;

    x <== a[0] + a[1];
    y <== a[2];
    sum <== x + y;
}

component main = ParserForms();
