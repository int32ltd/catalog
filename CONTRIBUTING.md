# Contributing

Thanks for contributing. Three things to know before you open a pull request.

## Checks

Every pull request runs the `Rust` check, which must pass:

```
cargo fmt --all --check
cargo clippy --workspace --all-targets --locked
cargo test --workspace --locked
```

Warnings fail the build. A change to the API changes the `.proto` files in
[`proto/`](./proto/) first; a change to the schema adds a migration in
[`migrations/`](./migrations/).

## License

This project is licensed under the [Apache License 2.0](./LICENSE). By
contributing you agree that your contributions will be licensed under the same
terms.

## Contributor License Agreement

All contributors must sign the [Individual Contributor License
Agreement](./CLA.md) once. The process is automated:

1. Open your pull request.
2. The CLA Assistant bot comments on the PR if you have not signed yet.
3. Reply with this exact comment:

       I have read the CLA Document and I hereby sign the CLA

4. The bot records your signature and the `CLA Assistant` check turns green.
   You never need to sign again for this repository.

If you are contributing on behalf of an employer, make sure you have your
employer's permission before signing (see section 4 of the CLA).
