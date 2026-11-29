// zmail proton-harness: two-password mode for the zmail front
// (cmd/server/zmail_front.go). Added next to go-proton-api's own files at
// build time; see docker/proton-harness/README.md. Test-only; under
// go-proton-api's MIT licence like the patches.

package server

// ZmailSetLoginPassword gives a user a login password of its own, as
// Proton's two-password mode does: SRP then checks this password, while
// the keys stay locked with the password the user was created with (the
// mailbox password).
func (s *Server) ZmailSetLoginPassword(userID string, password []byte) error {
	return s.b.ZmailSetLoginPassword(userID, password)
}
