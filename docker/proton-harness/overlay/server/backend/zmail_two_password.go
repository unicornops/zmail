// zmail proton-harness: two-password mode for the zmail front
// (cmd/server/zmail_front.go). Added next to go-proton-api's own files at
// build time; see docker/proton-harness/README.md. Test-only; under
// go-proton-api's MIT licence like the patches.

package backend

import "github.com/ProtonMail/go-srp"

// ZmailSetLoginPassword replaces the account's SRP verifier with one for
// password, leaving its keys and key salt alone. The SRP salt stays the
// first srpSaltLen bytes of the account salt (srp-salt.patch), through a
// capped slice so go-srp's append cannot overwrite the key salt.
func (b *Backend) ZmailSetLoginPassword(userID string, password []byte) error {
	return writeBackendRet(b, func(b *unsafeBackend) error {
		return b.withAcc(userID, func(acc *account) error {
			srpAuth, err := srp.NewAuthForVerifier(password, modulus, acc.salt[:srpSaltLen:srpSaltLen])
			if err != nil {
				return err
			}

			verifier, err := srpAuth.GenerateVerifier(2048)
			if err != nil {
				return err
			}

			acc.verifier = verifier

			return nil
		})
	})
}
