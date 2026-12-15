# pero-basic

The smallest recipe the public engine runs end to end: a page image goes to the PERO service, `pero.to_doc` turns the reply into an ALTO document, the runner writes it.

```
archaic-recipes run examples/pero-basic/recipe.yaml --input <dir of images> --out <dir> --services examples/pero-basic/services.example.yaml
```

`crates/archaic-recipes-cli/tests/e2e_example.rs` runs it against a mock PERO service that replays `fixtures/page.pero.json` (a recorded reply for `fixtures/page.jpg`). No GPU, no network, no private crate. The recorded reply is PERO's own output for that page (its ALTO, the page size, the line texts and ids); the page's file name in it was replaced by `page`.

The page is a public-domain newspaper page of the Biblioteca Nacional de España (Hemeroteca Digital), from the Hugging Face dataset of nineteenth-century newspaper pages of that library (CC BY 4.0). Imágenes procedentes de los fondos de la Biblioteca Nacional de España.

Limit: the public CLI writes ALTO only; other formats come from the transforms of the private pack.
