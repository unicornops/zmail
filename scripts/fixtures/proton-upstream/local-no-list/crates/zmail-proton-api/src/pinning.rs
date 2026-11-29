// Fixture: a code port of dialer_pinning.go. It holds no pin-sha256 lines of
// its own (the list is in pins.txt), only pins in test strings, so the check
// must not compare it with Bridge's list.
const TRUSTED_API_PINS: &str = include_str!("pins.txt");

#[test]
fn parses_a_pin() {
    let pins = PinSet::parse("pin-sha256=\"w8Iej+c8CZbEzpfZigKNhMQF1/ZM9EOLj7sR10YYCMM=\"");
    let current = "drtmcR2kFkM8qJClsuWgUzxgBkePfRCkRpqUesyDmeE=";
}
