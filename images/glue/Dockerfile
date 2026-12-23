# The three services of `glue`. Build from the repository root:
#   docker build -f images/glue/Dockerfile --target builder -t glue-builder .
#   docker build -f images/glue/Dockerfile --target publisher -t glue-publisher .
# `builder` compiles what people type and holds the toolchain, `glue`, the sources a function can use, and nothing else: a compiler can read what is in
# its image. It needs no network. `publisher` is `glue` alone; it puts itself into the image of every function, in front of the function's own program.
FROM rust:1-slim-trixie@sha256:bdf548b9314415469f081d13981d641e7720fb716ca288af2006993cdf8fd819 AS made
WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY crates crates
RUN cargo build --release --locked -p archaic-glue-cli && strip target/release/glue
COPY images/glue/offered images/glue/offered
# at the place where a build looks for it: the folder names itself in its own settings
RUN cp Cargo.lock images/glue/offered/ && target/release/glue vendor --workspace images/glue/offered --out /opt/glue/vendor

FROM rust:1-slim-trixie@sha256:bdf548b9314415469f081d13981d641e7720fb716ca288af2006993cdf8fd819 AS builder
COPY --from=made /src/target/release/glue /usr/local/bin/glue
COPY --from=made /opt/glue/vendor /opt/glue/vendor
# /work is the one folder it can write in
ENV TMPDIR=/work
USER 65532:65532
EXPOSE 8000
# the port comes after these
ENTRYPOINT ["glue", "builder", "--closed", "--vendor", "/opt/glue/vendor", "--work", "/work/glue", "--key-file", "/run/secrets/receipt"]

FROM gcr.io/distroless/cc-debian13@sha256:147226966a55b5d45e282d5c504872f2b0abcc2ef2a3a7eba44f8e175f872bdd AS publisher
COPY --from=made /src/target/release/glue /glue
USER 65532:65532
EXPOSE 8000
# where to push, the account and the port come after these
ENTRYPOINT ["/glue", "publisher", "--closed", "--key-file", "/run/secrets/receipt"]
