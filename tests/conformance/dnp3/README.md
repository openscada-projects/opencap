# DNP3 conformance vectors

For the `dnp3` driver (ADR-0014, ADR-0015). Format 1 (`../README.md`), read by
`engine/drivers/dnp3/tests/conformance.rs`.

- `addresses/` (`dnp3/addresses`): `input` is `{address, dtype}`; `expected` is `{point, index, attribute[, mask]}` or
  `{error}`. Written by hand from the address grammar of [the driver page](../../../docs/drivers/dnp3/index.md) and
  the address descriptions of PTC's DNP Client driver help.
