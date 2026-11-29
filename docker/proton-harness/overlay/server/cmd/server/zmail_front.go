// zmail proton-harness: a front for go-proton-api's fake server.
//
// The front serves the API on the harness's fixed TLS port and passes each
// request on to the fake server, which listens on a random loopback port
// without TLS. On the way it adds what the fake server cannot do on its own:
//
//   - sign-in scenarios for users created through the control API: TOTP
//     two-factor authentication with a known secret, two-password mode (a
//     mailbox password of its own) and human verification (code 9001);
//   - a record of every draft and send request, with the send packages'
//     recipients and package types and, where the package carries its
//     session key (clear and clear MIME packages), the decrypted body;
//   - faults: the next N requests to a route are answered with a chosen
//     status, Proton code and Retry-After, or the connection is dropped.
//
// The control API is plain HTTP on --control-addr (127.0.0.1:18081 by
// default in scripts/proton-harness.sh). It is a test double's back door:
// it has no authentication and must only ever listen on loopback (or inside
// a container whose port is published on loopback only).
//
//	POST   /users                      create a user: {"username", "password",
//	                                   "mailbox_password", "totp_secret",
//	                                   "human_verification"}
//	GET    /totp/{username}            {"code"}: the user's current TOTP code
//	POST   /human-verification/{token} mark a 9001 token as completed, as the
//	                                   user finishing verify.proton.me would
//	POST   /faults                     arm a fault: {"method", "path",
//	                                   "count", "status", "code", "error",
//	                                   "retry_after", "drop"}
//	GET    /faults, DELETE /faults     list or clear the armed faults
//	GET    /sent, DELETE /sent         the send requests seen
//	GET    /requests, DELETE /requests every API request seen (method, path,
//	                                   status), oldest first
//
// See docker/proton-harness/README.md. Test-only; under go-proton-api's MIT
// licence like the patches.
package main

import (
	"bytes"
	"crypto/hmac"
	"crypto/rand"
	"crypto/sha1"
	"encoding/base32"
	"encoding/base64"
	"encoding/binary"
	"encoding/hex"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"log"
	"net"
	"net/http"
	"net/url"
	"strings"
	"sync"
	"time"

	"github.com/ProtonMail/go-proton-api"
	"github.com/ProtonMail/go-proton-api/server"
	"github.com/ProtonMail/gopenpgp/v2/crypto"
)

// Answers the front gives where it plays Proton. Proton's real answers
// are not all documented; each choice is noted in the README.
const (
	// hvStatus and the 9001 body follow go-proton-api's APIHVDetails.
	hvStatus = http.StatusUnprocessableEntity
	// wrongTOTPCode is what the front answers a wrong TOTP code with:
	// Proton's "wrong password" code, as Bridge treats a refused code.
	wrongTOTPCode = proton.PasswordWrong
	// scopeCode answers a call made before the second factor.
	scopeCode = 9101
)

type front struct {
	listener    net.Listener
	controlAddr string

	server   *server.Server
	upstream *url.URL
	client   *http.Client

	mu       sync.Mutex
	users    map[string]*scenarioUser // by lower-case username
	sessions map[string]*session      // by session UID
	hvTokens map[string]*hvToken
	faults   []*fault
	drafts   map[string]draftRecord // by draft ID
	sent     []sentMessage
	requests []requestRecord
}

type scenarioUser struct {
	username          string
	userID            string
	totpSecret        []byte
	twoPassword       bool
	humanVerification bool
	// hvToken is the token the last 9001 answer carried.
	hvToken string
}

type session struct {
	user       *scenarioUser
	pending2FA bool
}

type hvToken struct {
	username  string
	completed bool
	used      bool
}

type fault struct {
	Method     string `json:"method"`
	Path       string `json:"path"`
	Count      int    `json:"count"`
	Status     int    `json:"status"`
	Code       int    `json:"code"`
	Error      string `json:"error"`
	RetryAfter string `json:"retry_after"`
	// Drop is "before" (close the connection without passing the request
	// on) or "after" (pass it on, then close without the answer).
	Drop string `json:"drop"`
	Used int    `json:"used"`
}

func (f *fault) matches(r *http.Request) bool {
	if f.Count <= 0 {
		return false
	}

	if f.Method != "" && !strings.EqualFold(f.Method, r.Method) {
		return false
	}

	if prefix, ok := strings.CutSuffix(f.Path, "*"); ok {
		return strings.HasPrefix(r.URL.Path, prefix)
	}

	return r.URL.Path == f.Path
}

type requestRecord struct {
	Method string `json:"method"`
	Path   string `json:"path"`
	Status int    `json:"status"`
	// Fault is set when an armed fault answered (or dropped) the request.
	Fault bool `json:"fault"`
}

// draftRecord is what the last create or update of a draft asked for,
// without the (encrypted) body.
type draftRecord struct {
	Subject    string   `json:"subject"`
	Sender     string   `json:"sender"`
	To         []string `json:"to"`
	CC         []string `json:"cc"`
	BCC        []string `json:"bcc"`
	ReplyTos   []string `json:"reply_tos"`
	ExternalID string   `json:"external_id"`
	MIMEType   string   `json:"mime_type"`
	ParentID   string   `json:"parent_id"`
	Action     *int     `json:"action"`
}

type sentMessage struct {
	DraftID  string          `json:"draft_id"`
	Status   int             `json:"status"`
	Draft    *draftRecord    `json:"draft"`
	Packages []sentPackage   `json:"packages"`
}

type sentPackage struct {
	Type       int            `json:"type"`
	MIMEType   string         `json:"mime_type"`
	Recipients map[string]int `json:"recipients"`
	// Body is the decrypted body when the package carries its session
	// key (clear and clear MIME packages); otherwise empty.
	Body string `json:"body"`
	// BodyError says why a body that should decrypt did not.
	BodyError string `json:"body_error,omitempty"`
}

func newFront(listener net.Listener, controlAddr string) *front {
	return &front{
		listener:    listener,
		controlAddr: controlAddr,
		users:       make(map[string]*scenarioUser),
		sessions:    make(map[string]*session),
		hvTokens:    make(map[string]*hvToken),
		drafts:      make(map[string]draftRecord),
	}
}

// start serves the API (and the control API, when asked) in the
// background, passing requests on to s.
func (f *front) start(s *server.Server) error {
	upstream, err := url.Parse(s.GetHostURL())
	if err != nil {
		return err
	}

	f.server = s
	f.upstream = upstream
	f.client = &http.Client{
		Transport: &http.Transport{Proxy: nil, MaxIdleConnsPerHost: 16},
		// The fake server never redirects; pass any redirect on as it is.
		CheckRedirect: func(*http.Request, []*http.Request) error { return http.ErrUseLastResponse },
	}

	api := &http.Server{Handler: http.HandlerFunc(f.serveAPI), ReadHeaderTimeout: 30 * time.Second}

	go func() {
		log.Printf("zmail front: API passed on to %s", upstream)

		if err := api.Serve(f.listener); err != nil && !errors.Is(err, http.ErrServerClosed) {
			log.Fatalf("zmail front: API: %v", err)
		}
	}()

	if f.controlAddr == "" {
		return nil
	}

	listener, err := net.Listen("tcp", f.controlAddr)
	if err != nil {
		return fmt.Errorf("zmail front: control API: %w", err)
	}

	control := &http.Server{Handler: f.controlMux(), ReadHeaderTimeout: 30 * time.Second}

	go func() {
		log.Printf("zmail front: control API on %s", f.controlAddr)

		if err := control.Serve(listener); err != nil && !errors.Is(err, http.ErrServerClosed) {
			log.Fatalf("zmail front: control API: %v", err)
		}
	}()

	return nil
}

// --- The API ---------------------------------------------------------------

type answer struct {
	status int
	header http.Header
	body   []byte
}

func jsonAnswer(status int, value any) answer {
	body, err := json.Marshal(value)
	if err != nil {
		panic(err)
	}

	header := http.Header{}
	header.Set("Content-Type", "application/json")

	return answer{status: status, header: header, body: body}
}

func apiError(status int, code int, message string, details any) answer {
	body := map[string]any{"Code": code, "Error": message}
	if details != nil {
		body["Details"] = details
	}

	return jsonAnswer(status, body)
}

func (f *front) serveAPI(w http.ResponseWriter, r *http.Request) {
	body, err := io.ReadAll(r.Body)
	if err != nil {
		http.Error(w, err.Error(), http.StatusBadRequest)
		return
	}

	record := requestRecord{Method: r.Method, Path: r.URL.Path}

	defer func() {
		f.mu.Lock()
		f.requests = append(f.requests, record)
		f.mu.Unlock()
	}()

	if armed := f.takeFault(r); armed != nil {
		record.Fault = true

		switch armed.Drop {
		case "before":
			record.Status = 0
			dropConnection(w)

			return
		case "after":
			if _, err := f.forward(r, body); err != nil {
				log.Printf("zmail front: %s %s: %v", r.Method, r.URL.Path, err)
			}

			record.Status = 0
			dropConnection(w)

			return
		}

		a := faultAnswer(armed)
		record.Status = a.status
		writeAnswer(w, a)

		return
	}

	a := f.handle(r, body)
	record.Status = a.status
	writeAnswer(w, a)
}

// handle plays the scenarios around one request and passes it on.
func (f *front) handle(r *http.Request, body []byte) answer {
	uid := r.Header.Get("x-pm-uid")

	switch {
	case r.Method == http.MethodPost && r.URL.Path == "/auth/v4":
		return f.handleAuth(r, body)

	case r.Method == http.MethodPost && r.URL.Path == "/auth/v4/2fa":
		return f.handle2FA(uid, body)

	case r.Method == http.MethodPost && r.URL.Path == "/auth/v4/refresh":
		return f.handleRefresh(r, body)
	}

	if f.pending2FA(uid) && !(r.Method == http.MethodDelete && r.URL.Path == "/auth/v4") {
		return apiError(http.StatusForbidden, scopeCode, "harness: the session needs its second factor first", nil)
	}

	a, err := f.forward(r, body)
	if err != nil {
		return apiError(http.StatusBadGateway, 0, err.Error(), nil)
	}

	f.recordMail(r, body, a)

	return a
}

func (f *front) handleAuth(r *http.Request, body []byte) answer {
	var req struct {
		Username string
	}

	_ = json.Unmarshal(body, &req)

	user := f.user(req.Username)

	if user != nil && user.humanVerification {
		if refusal, ok := f.checkHumanVerification(user, r); !ok {
			return refusal
		}
	}

	a, err := f.forward(r, body)
	if err != nil {
		return apiError(http.StatusBadGateway, 0, err.Error(), nil)
	}

	if user == nil || a.status != http.StatusOK {
		return a
	}

	return f.rewriteAuth(user, a, true)
}

// checkHumanVerification answers 9001 until the request carries a token
// the control API has marked completed. Each token signs in once.
func (f *front) checkHumanVerification(user *scenarioUser, r *http.Request) (answer, bool) {
	token := r.Header.Get("x-pm-human-verification-token")
	kind := r.Header.Get("x-pm-human-verification-token-type")

	f.mu.Lock()
	defer f.mu.Unlock()

	if token != "" {
		known, ok := f.hvTokens[token]

		switch {
		case !ok || known.used || known.username != user.username:
			return apiError(hvStatus, int(proton.HumanValidationInvalidToken), "harness: unknown or used human verification token", nil), false
		case known.completed && kind == "captcha":
			known.used = true
			user.hvToken = ""

			return answer{}, true
		}
	}

	if user.hvToken == "" || f.hvTokens[user.hvToken].used {
		user.hvToken = "hv-" + randomHex(12)
		f.hvTokens[user.hvToken] = &hvToken{username: user.username}
	}

	return apiError(hvStatus, int(proton.HumanVerificationRequired), "Human verification required", map[string]any{
		"HumanVerificationMethods": []string{"captcha"},
		"HumanVerificationToken":   user.hvToken,
	}), false
}

func (f *front) handleRefresh(r *http.Request, body []byte) answer {
	a, err := f.forward(r, body)
	if err != nil {
		return apiError(http.StatusBadGateway, 0, err.Error(), nil)
	}

	if a.status != http.StatusOK {
		return a
	}

	var res struct {
		UID string
	}

	if err := json.Unmarshal(a.body, &res); err != nil {
		return a
	}

	f.mu.Lock()
	known := f.sessions[res.UID]
	f.mu.Unlock()

	if known == nil {
		return a
	}

	return f.rewriteAuth(known.user, a, false)
}

// rewriteAuth gives a scenario user's session answer the two-factor and
// password mode fields Proton would send.
func (f *front) rewriteAuth(user *scenarioUser, a answer, login bool) answer {
	var res map[string]any

	decoder := json.NewDecoder(bytes.NewReader(a.body))
	decoder.UseNumber()

	if err := decoder.Decode(&res); err != nil {
		return a
	}

	if user.totpSecret != nil {
		res["2FA"] = map[string]any{"Enabled": 1, "FIDO2": map[string]any{"AuthenticationOptions": nil, "RegisteredKeys": nil}}
	}

	if user.twoPassword {
		res["PasswordMode"] = 2
	}

	if login {
		uid, _ := res["UID"].(string)

		f.mu.Lock()
		f.sessions[uid] = &session{user: user, pending2FA: user.totpSecret != nil}
		f.mu.Unlock()

		if user.totpSecret != nil {
			res["Scope"] = "twofactor"
		}
	}

	out := jsonAnswer(a.status, res)

	for name, values := range a.header {
		if !strings.EqualFold(name, "Content-Length") && !strings.EqualFold(name, "Content-Type") {
			out.header[name] = values
		}
	}

	return out
}

func (f *front) handle2FA(uid string, body []byte) answer {
	var req struct {
		TwoFactorCode string
	}

	if err := json.Unmarshal(body, &req); err != nil {
		return apiError(http.StatusBadRequest, int(proton.InvalidValue), "harness: unreadable 2FA request", nil)
	}

	f.mu.Lock()
	defer f.mu.Unlock()

	known := f.sessions[uid]
	if known == nil || !known.pending2FA {
		return apiError(http.StatusUnprocessableEntity, int(proton.InvalidValue), "harness: no second factor is pending for this session", nil)
	}

	if !totpMatches(known.user.totpSecret, req.TwoFactorCode, time.Now()) {
		return apiError(http.StatusUnprocessableEntity, int(wrongTOTPCode), "Incorrect login credentials. Please try again.", nil)
	}

	known.pending2FA = false

	return jsonAnswer(http.StatusOK, map[string]any{"Code": 1000, "Scopes": []string{"full", "self", "mail"}})
}

func (f *front) pending2FA(uid string) bool {
	if uid == "" {
		return false
	}

	f.mu.Lock()
	defer f.mu.Unlock()

	known := f.sessions[uid]

	return known != nil && known.pending2FA
}

func (f *front) user(username string) *scenarioUser {
	f.mu.Lock()
	defer f.mu.Unlock()

	return f.users[strings.ToLower(username)]
}

// forward passes a request on to the fake server and reads its answer.
func (f *front) forward(r *http.Request, body []byte) (answer, error) {
	target := *f.upstream
	target.Path = r.URL.Path
	target.RawPath = r.URL.RawPath
	target.RawQuery = r.URL.RawQuery

	req, err := http.NewRequest(r.Method, target.String(), bytes.NewReader(body))
	if err != nil {
		return answer{}, err
	}

	for name, values := range r.Header {
		if !hopHeader(name) {
			req.Header[name] = values
		}
	}

	res, err := f.client.Do(req)
	if err != nil {
		return answer{}, err
	}
	defer res.Body.Close()

	resBody, err := io.ReadAll(res.Body)
	if err != nil {
		return answer{}, err
	}

	header := http.Header{}

	for name, values := range res.Header {
		if !hopHeader(name) && !strings.EqualFold(name, "Content-Length") {
			header[name] = values
		}
	}

	return answer{status: res.StatusCode, header: header, body: resBody}, nil
}

func hopHeader(name string) bool {
	switch strings.ToLower(name) {
	case "connection", "keep-alive", "proxy-connection", "transfer-encoding", "upgrade", "te", "trailer":
		return true
	}

	return false
}

func writeAnswer(w http.ResponseWriter, a answer) {
	for name, values := range a.header {
		w.Header()[name] = values
	}

	w.WriteHeader(a.status)
	_, _ = w.Write(a.body)
}

// dropConnection closes the client's connection without an answer, as a
// reset connection does.
func dropConnection(w http.ResponseWriter) {
	hijacker, ok := w.(http.Hijacker)
	if !ok {
		panic(http.ErrAbortHandler)
	}

	conn, _, err := hijacker.Hijack()
	if err != nil {
		panic(http.ErrAbortHandler)
	}

	// Skip the TLS close_notify, so the client sees the connection end
	// part-way rather than a clean close.
	if tlsConn, ok := conn.(interface{ NetConn() net.Conn }); ok {
		_ = tlsConn.NetConn().Close()
		return
	}

	_ = conn.Close()
}

func faultAnswer(armed *fault) answer {
	var a answer
	if armed.Code != 0 {
		message := armed.Error
		if message == "" {
			message = fmt.Sprintf("harness: injected %d (code %d)", armed.Status, armed.Code)
		}

		a = apiError(armed.Status, armed.Code, message, nil)
	} else {
		a = answer{status: armed.Status, header: http.Header{}}
	}

	if armed.RetryAfter != "" {
		a.header.Set("Retry-After", armed.RetryAfter)
	}

	return a
}

func (f *front) takeFault(r *http.Request) *fault {
	f.mu.Lock()
	defer f.mu.Unlock()

	for _, armed := range f.faults {
		if armed.matches(r) {
			armed.Count--
			armed.Used++

			taken := *armed

			return &taken
		}
	}

	return nil
}

// --- Recording mail --------------------------------------------------------

var reservedMessagePaths = map[string]bool{
	"import": true, "read": true, "unread": true, "delete": true, "label": true,
	"unlabel": true, "ids": true, "count": true, "forward": true, "unforward": true,
}

// emailAddress is an address as drafts carry it.
type emailAddress struct {
	Name    string
	Address string
}

type draftTemplate struct {
	Subject  string
	Sender   *emailAddress
	ToList   []*emailAddress
	CCList   []*emailAddress
	BCCList  []*emailAddress
	ReplyTos []*emailAddress
	// ExternalID and MIMEType as Zmail sends them.
	ExternalID string
	MIMEType   string
}

func addresses(list []*emailAddress) []string {
	out := []string{}

	for _, address := range list {
		if address != nil {
			out = append(out, address.Address)
		}
	}

	return out
}

func (f *front) recordMail(r *http.Request, body []byte, a answer) {
	id, isMessage := strings.CutPrefix(r.URL.Path, "/mail/v4/messages")
	if !isMessage {
		return
	}

	id = strings.TrimPrefix(id, "/")

	switch {
	// Creating a draft (a listing is a POST with X-HTTP-Method-Override).
	case r.Method == http.MethodPost && id == "" && r.Header.Get("X-HTTP-Method-Override") == "":
		if a.status != http.StatusOK {
			return
		}

		var req struct {
			Message  draftTemplate
			ParentID string
			Action   *int
		}

		var res struct {
			Message struct{ ID string }
		}

		if json.Unmarshal(body, &req) != nil || json.Unmarshal(a.body, &res) != nil {
			return
		}

		record := newDraftRecord(req.Message)
		record.ParentID = req.ParentID
		record.Action = req.Action

		f.mu.Lock()
		f.drafts[res.Message.ID] = record
		f.mu.Unlock()

	case r.Method == http.MethodPut && id != "" && !strings.Contains(id, "/") && !reservedMessagePaths[id]:
		if a.status != http.StatusOK {
			return
		}

		var req struct {
			Message draftTemplate
		}

		if json.Unmarshal(body, &req) != nil {
			return
		}

		f.mu.Lock()
		old := f.drafts[id]
		record := newDraftRecord(req.Message)
		record.ParentID, record.Action = old.ParentID, old.Action
		f.drafts[id] = record
		f.mu.Unlock()

	case r.Method == http.MethodPost && id != "" && !strings.Contains(id, "/") && !reservedMessagePaths[id]:
		var req proton.SendDraftReq

		if err := json.Unmarshal(body, &req); err != nil {
			log.Printf("zmail front: unreadable send request: %v", err)
			return
		}

		sent := sentMessage{DraftID: id, Status: a.status, Packages: []sentPackage{}}

		f.mu.Lock()
		if draft, ok := f.drafts[id]; ok {
			sent.Draft = &draft
		}
		f.mu.Unlock()

		for _, pkg := range req.Packages {
			sent.Packages = append(sent.Packages, recordPackage(pkg))
		}

		f.mu.Lock()
		f.sent = append(f.sent, sent)
		f.mu.Unlock()
	}
}

func newDraftRecord(template draftTemplate) draftRecord {
	record := draftRecord{
		Subject:    template.Subject,
		To:         addresses(template.ToList),
		CC:         addresses(template.CCList),
		BCC:        addresses(template.BCCList),
		ReplyTos:   addresses(template.ReplyTos),
		ExternalID: template.ExternalID,
		MIMEType:   template.MIMEType,
	}

	if template.Sender != nil {
		record.Sender = template.Sender.Address
	}

	return record
}

func recordPackage(pkg *proton.MessagePackage) sentPackage {
	out := sentPackage{
		Type:       int(pkg.Type),
		MIMEType:   string(pkg.MIMEType),
		Recipients: make(map[string]int),
	}

	for email, recipient := range pkg.Addresses {
		if recipient != nil {
			out.Recipients[email] = int(recipient.Type)
		}
	}

	if pkg.BodyKey == nil {
		return out
	}

	body, err := decryptPackageBody(pkg)
	if err != nil {
		out.BodyError = err.Error()
		return out
	}

	out.Body = body

	return out
}

// decryptPackageBody opens a package body with the session key a clear
// package carries in the open.
func decryptPackageBody(pkg *proton.MessagePackage) (string, error) {
	key, err := base64.StdEncoding.DecodeString(pkg.BodyKey.Key)
	if err != nil {
		return "", fmt.Errorf("body key: %w", err)
	}

	data, err := base64.StdEncoding.DecodeString(pkg.Body)
	if err != nil {
		return "", fmt.Errorf("body: %w", err)
	}

	plain, err := crypto.NewSessionKeyFromToken(key, pkg.BodyKey.Algorithm).Decrypt(data)
	if err != nil {
		return "", fmt.Errorf("decrypt: %w", err)
	}

	return string(plain.GetBinary()), nil
}

// --- TOTP --------------------------------------------------------------------

// totpCode is RFC 6238's TOTP with Proton's (and every authenticator
// app's) defaults: HMAC-SHA1, 30-second steps, six digits.
func totpCode(secret []byte, at time.Time) string {
	var counter [8]byte

	binary.BigEndian.PutUint64(counter[:], uint64(at.Unix()/30))

	mac := hmac.New(sha1.New, secret)
	mac.Write(counter[:])
	sum := mac.Sum(nil)

	offset := sum[len(sum)-1] & 0x0f
	value := binary.BigEndian.Uint32(sum[offset:offset+4]) & 0x7fffffff

	return fmt.Sprintf("%06d", value%1_000_000)
}

// totpMatches accepts the code for now and one step either side, as
// authenticator clocks drift.
func totpMatches(secret []byte, code string, now time.Time) bool {
	for _, step := range []time.Duration{0, -30 * time.Second, 30 * time.Second} {
		if hmac.Equal([]byte(totpCode(secret, now.Add(step))), []byte(strings.TrimSpace(code))) {
			return true
		}
	}

	return false
}

func decodeTOTPSecret(secret string) ([]byte, error) {
	clean := strings.ToUpper(strings.ReplaceAll(secret, " ", ""))

	return base32.StdEncoding.WithPadding(base32.NoPadding).DecodeString(strings.TrimRight(clean, "="))
}

func randomHex(n int) string {
	buf := make([]byte, n)
	if _, err := rand.Read(buf); err != nil {
		panic(err)
	}

	return hex.EncodeToString(buf)
}

// --- The control API ---------------------------------------------------------

func (f *front) controlMux() *http.ServeMux {
	mux := http.NewServeMux()

	mux.HandleFunc("POST /users", f.controlCreateUser)
	mux.HandleFunc("GET /totp/{username}", f.controlTOTP)
	mux.HandleFunc("POST /human-verification/{token}", f.controlCompleteHV)

	mux.HandleFunc("POST /faults", f.controlArmFault)
	mux.HandleFunc("GET /faults", func(w http.ResponseWriter, _ *http.Request) {
		f.mu.Lock()
		defer f.mu.Unlock()

		writeJSON(w, http.StatusOK, nonNil(f.faults))
	})
	mux.HandleFunc("DELETE /faults", func(w http.ResponseWriter, _ *http.Request) {
		f.mu.Lock()
		f.faults = nil
		f.mu.Unlock()

		w.WriteHeader(http.StatusNoContent)
	})

	mux.HandleFunc("GET /sent", func(w http.ResponseWriter, _ *http.Request) {
		f.mu.Lock()
		defer f.mu.Unlock()

		writeJSON(w, http.StatusOK, nonNil(f.sent))
	})
	mux.HandleFunc("DELETE /sent", func(w http.ResponseWriter, _ *http.Request) {
		f.mu.Lock()
		f.sent = nil
		f.mu.Unlock()

		w.WriteHeader(http.StatusNoContent)
	})

	mux.HandleFunc("GET /requests", func(w http.ResponseWriter, _ *http.Request) {
		f.mu.Lock()
		defer f.mu.Unlock()

		writeJSON(w, http.StatusOK, nonNil(f.requests))
	})
	mux.HandleFunc("DELETE /requests", func(w http.ResponseWriter, _ *http.Request) {
		f.mu.Lock()
		f.requests = nil
		f.mu.Unlock()

		w.WriteHeader(http.StatusNoContent)
	})

	return mux
}

func nonNil[T any](values []T) []T {
	if values == nil {
		return []T{}
	}

	return values
}

func writeJSON(w http.ResponseWriter, status int, value any) {
	w.Header().Set("Content-Type", "application/json")
	w.WriteHeader(status)
	_ = json.NewEncoder(w).Encode(value)
}

func controlError(w http.ResponseWriter, status int, err error) {
	writeJSON(w, status, map[string]string{"error": err.Error()})
}

func (f *front) controlCreateUser(w http.ResponseWriter, r *http.Request) {
	var req struct {
		Username          string `json:"username"`
		Password          string `json:"password"`
		MailboxPassword   string `json:"mailbox_password"`
		TOTPSecret        string `json:"totp_secret"`
		HumanVerification bool   `json:"human_verification"`
	}

	if err := json.NewDecoder(r.Body).Decode(&req); err != nil {
		controlError(w, http.StatusBadRequest, err)
		return
	}

	if req.Username == "" || req.Password == "" {
		controlError(w, http.StatusBadRequest, errors.New("username and password are required"))
		return
	}

	if f.user(req.Username) != nil {
		controlError(w, http.StatusConflict, fmt.Errorf("user %s already exists", req.Username))
		return
	}

	user := &scenarioUser{
		username:          strings.ToLower(req.Username),
		twoPassword:       req.MailboxPassword != "",
		humanVerification: req.HumanVerification,
	}

	if req.TOTPSecret != "" {
		secret, err := decodeTOTPSecret(req.TOTPSecret)
		if err != nil || len(secret) == 0 {
			controlError(w, http.StatusBadRequest, fmt.Errorf("totp_secret is not base32: %v", err))
			return
		}

		user.totpSecret = secret
	}

	// The keys are locked with the mailbox password in two-password mode,
	// and the login password then gets an SRP verifier of its own.
	keyPassword := req.Password
	if user.twoPassword {
		keyPassword = req.MailboxPassword
	}

	userID, addrID, err := f.server.CreateUser(req.Username, []byte(keyPassword))
	if err != nil {
		controlError(w, http.StatusInternalServerError, err)
		return
	}

	if user.twoPassword {
		if err := f.server.ZmailSetLoginPassword(userID, []byte(req.Password)); err != nil {
			controlError(w, http.StatusInternalServerError, err)
			return
		}
	}

	user.userID = userID

	f.mu.Lock()
	f.users[user.username] = user
	f.mu.Unlock()

	writeJSON(w, http.StatusOK, map[string]string{
		"user_id":    userID,
		"address_id": addrID,
		"email":      req.Username + "@" + f.server.GetDomain(),
	})
}

func (f *front) controlTOTP(w http.ResponseWriter, r *http.Request) {
	user := f.user(r.PathValue("username"))
	if user == nil || user.totpSecret == nil {
		controlError(w, http.StatusNotFound, fmt.Errorf("no TOTP user %s", r.PathValue("username")))
		return
	}

	writeJSON(w, http.StatusOK, map[string]string{"code": totpCode(user.totpSecret, time.Now())})
}

func (f *front) controlCompleteHV(w http.ResponseWriter, r *http.Request) {
	f.mu.Lock()
	defer f.mu.Unlock()

	token, ok := f.hvTokens[r.PathValue("token")]
	if !ok || token.used {
		controlError(w, http.StatusNotFound, fmt.Errorf("no pending human verification token %s", r.PathValue("token")))
		return
	}

	token.completed = true

	w.WriteHeader(http.StatusNoContent)
}

func (f *front) controlArmFault(w http.ResponseWriter, r *http.Request) {
	var armed fault

	if err := json.NewDecoder(r.Body).Decode(&armed); err != nil {
		controlError(w, http.StatusBadRequest, err)
		return
	}

	if armed.Count == 0 {
		armed.Count = 1
	}

	armed.Used = 0

	switch {
	case armed.Path == "":
		controlError(w, http.StatusBadRequest, errors.New("path is required"))
		return
	case armed.Drop != "" && armed.Drop != "before" && armed.Drop != "after":
		controlError(w, http.StatusBadRequest, errors.New(`drop is "before", "after" or empty`))
		return
	case armed.Drop == "" && (armed.Status < 400 || armed.Status > 599):
		controlError(w, http.StatusBadRequest, errors.New("status must be 4xx or 5xx (or drop the connection)"))
		return
	}

	f.mu.Lock()
	f.faults = append(f.faults, &armed)
	f.mu.Unlock()

	w.WriteHeader(http.StatusNoContent)
}
