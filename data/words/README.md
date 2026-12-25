# Words for secrets on paper

`english.txt` is the English word list of BIP 39 ("Mnemonic code for generating deterministic keys", by
Marek Palatinus, Pavol Rusnak, Aaron Voisine and Sean Bowe), unchanged, under the MIT licence:
<https://github.com/bitcoin/bips/blob/master/bip-0039/english.txt>. SHA-256:
`2f5eed53a4727b4bf8880d8f3f199efc90e58503646d9ff8eff3a2ed3b24dbda`.

It has 2,048 words, so each stands for 11 bits, and the first four letters are enough to tell any two
apart. `cargo xtask keys` writes the root keys and passphrases in them (note 0042, section 3), because
people copy words by hand far better than numbers. Nothing here has to do with any currency.
