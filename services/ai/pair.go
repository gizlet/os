package main

import (
	"context"
	"crypto/ecdsa"
	"crypto/elliptic"
	"crypto/rand"
	"crypto/sha256"
	"crypto/subtle"
	"crypto/tls"
	"crypto/x509"
	"crypto/x509/pkix"
	"errors"
	"fmt"
	"math/big"
	"net"
	"net/http"
	"net/netip"
	"os"
	"os/signal"
	"path/filepath"
	"strings"
	"sync"
	"syscall"
	"time"

	"github.com/skip2/go-qrcode"
)

const pairingDuration = 5 * time.Minute

const pairPage = `<!doctype html>
<html lang="en"><meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>Gizlet AI setup</title>
<style>
  :root { color-scheme: light dark; font: 1.1rem system-ui, sans-serif; }
  body { box-sizing: border-box; max-width: 30rem; margin: 3rem auto; padding: 0 1rem; }
  form, label { display: grid; gap: .5rem; }
  form { gap: 1rem; }
  input, button { border: 1px solid GrayText; border-radius: .4rem; padding: .7rem; font: inherit; }
  button { background: #2563eb; color: white; border-color: transparent; }
</style>
<main>
<h1>Gizlet AI setup</h1>
<form method="post" autocomplete="off">
  <label>OpenAI API key <input name="api_key" type="password" required maxlength="512" spellcheck="false"></label>
  <label>Chat model <input name="chat_model" required maxlength="256" placeholder="e.g. gpt-4o-mini" autocapitalize="off" spellcheck="false"></label>
  <label>Speech model <input name="speech_model" required maxlength="256" placeholder="e.g. gpt-4o-mini-tts" autocapitalize="off" spellcheck="false"></label>
  <button type="submit">Save to device</button>
</form>
</main></html>`

type pairing struct {
	state    string
	host     string
	path     string
	deadline time.Time
	done     chan struct{}
	lock     sync.Mutex
	saved    bool
}

func (session *pairing) ServeHTTP(writer http.ResponseWriter, request *http.Request) {
	writer.Header().Set("Cache-Control", "no-store")
	writer.Header().Set("Referrer-Policy", "same-origin")
	writer.Header().Set("X-Content-Type-Options", "nosniff")
	writer.Header().Set("Content-Security-Policy", "default-src 'none'; style-src 'unsafe-inline'; form-action 'self'; base-uri 'none'; frame-ancestors 'none'")
	if request.Host != session.host || subtle.ConstantTimeCompare([]byte(request.URL.EscapedPath()), []byte(session.path)) != 1 {
		http.NotFound(writer, request)
		return
	}
	if request.Method == http.MethodPost && request.Header.Get("Origin") != "https://"+session.host {
		http.Error(writer, "Open the QR link in your browser and try again.", http.StatusForbidden)
		return
	}
	if request.Method == http.MethodPost {
		request.Body = http.MaxBytesReader(writer, request.Body, 4096)
		if request.ParseForm() != nil {
			http.Error(writer, "Invalid setup form.", http.StatusBadRequest)
			return
		}
	}
	session.lock.Lock()
	defer session.lock.Unlock()
	if session.saved || !time.Now().Before(session.deadline) {
		http.Error(writer, "This setup link has expired.", http.StatusGone)
		return
	}
	switch request.Method {
	case http.MethodGet:
		writer.Header().Set("Content-Type", "text/html; charset=utf-8")
		_, _ = fmt.Fprint(writer, pairPage)
	case http.MethodPost:
		config := configuration{
			Key:         request.PostForm.Get("api_key"),
			ChatModel:   request.PostForm.Get("chat_model"),
			SpeechModel: request.PostForm.Get("speech_model"),
		}
		if !config.valid() {
			http.Error(writer, "Enter a key and two model IDs without spaces.", http.StatusBadRequest)
			return
		}
		if saveConfig(session.state, config) != nil {
			http.Error(writer, "Could not save settings on this device.", http.StatusInternalServerError)
			return
		}
		session.saved = true
		writer.Header().Set("Content-Type", "text/plain; charset=utf-8")
		_, _ = fmt.Fprintln(writer, "OpenAI settings saved. You can close this tab.")
		close(session.done)
	default:
		writer.Header().Set("Allow", "GET, POST")
		http.Error(writer, "Method unavailable.", http.StatusMethodNotAllowed)
	}
}

// pair serves the setup form and shows its link in the terminal until it is used or expires.
func pair(state, address string) error {
	return pairSession(state, address, func(link string, qr *qrcode.QRCode, fingerprint [32]byte, _ time.Time) error {
		showPairQR(qr)
		fmt.Printf("\nScan within five minutes on the same trusted Wi-Fi.\n%s\n", link)
		fmt.Printf("Temporary HTTPS certificate SHA-256 fingerprint\n%X\n", fingerprint)
		return nil
	}, nil)
}

// pairInBackground serves the setup form for the settings program, which
// shows the link that it records in the state folder while it runs.
func pairInBackground(state, address string) error {
	stop := make(chan os.Signal, 1)
	signal.Notify(stop, syscall.SIGTERM, os.Interrupt)
	defer os.Remove(filepath.Join(state, pairingFile))
	return pairSession(state, address, func(link string, _ *qrcode.QRCode, _ [32]byte, deadline time.Time) error {
		return writePairing(state, link, deadline)
	}, stop)
}

// pairSession serves the setup form until it is used, it expires or stop
// receives a signal; announce shows its link.
func pairSession(state, address string, announce func(link string, qr *qrcode.QRCode, fingerprint [32]byte, deadline time.Time) error, stop <-chan os.Signal) error {
	ip, err := netip.ParseAddr(address)
	if err != nil || !ip.Is4() || (!ip.IsPrivate() && !ip.IsLinkLocalUnicast()) {
		return errors.New("pair requires the handheld's private IPv4 address")
	}
	listener, err := net.Listen("tcp4", net.JoinHostPort(ip.String(), "0"))
	if err != nil {
		return err
	}
	defer listener.Close()
	host := listener.Addr().String()
	deadline := time.Now().Add(pairingDuration)
	certificate, err := pairCertificate(ip, deadline)
	if err != nil {
		return err
	}
	session := &pairing{state: state, host: host, path: "/" + secret()[:32], deadline: deadline, done: make(chan struct{})}
	link := "https://" + session.host + session.path
	qr, err := qrcode.New(link, qrcode.Medium)
	if err != nil {
		return err
	}
	server := &http.Server{
		Handler:           session,
		ReadHeaderTimeout: 5 * time.Second,
		ReadTimeout:       10 * time.Second,
		WriteTimeout:      10 * time.Second,
		MaxHeaderBytes:    4096,
		TLSConfig:         &tls.Config{MinVersion: tls.VersionTLS12, Certificates: []tls.Certificate{certificate}},
	}
	server.SetKeepAlivesEnabled(false)
	result := make(chan error, 1)
	go func() { result <- server.ServeTLS(listener, "", "") }()
	if err := announce(link, qr, sha256.Sum256(certificate.Certificate[0]), deadline); err != nil {
		_ = server.Close()
		return err
	}
	timer := time.NewTimer(time.Until(deadline))
	defer timer.Stop()
	var outcome error
	select {
	case <-session.done:
	case <-timer.C:
		outcome = errors.New("setup link expired")
	case <-stop:
		outcome = errors.New("pairing stopped")
	case err := <-result:
		return err
	}
	ctx, cancel := context.WithTimeout(context.Background(), 2*time.Second)
	defer cancel()
	if err := server.Shutdown(ctx); err != nil {
		_ = server.Close()
	}
	if outcome == nil {
		fmt.Println("OpenAI settings saved.")
	}
	return outcome
}

func showPairQR(qr *qrcode.QRCode) {
	terminal, err := os.Stdout.Stat()
	if err != nil || terminal.Mode()&os.ModeCharDevice == 0 || os.Getenv("TERM") == "dumb" {
		fmt.Print(qr.ToSmallString(true))
		return
	}
	for _, row := range strings.Split(strings.TrimSuffix(qr.ToSmallString(true), "\n"), "\n") {
		fmt.Printf("\x1b[30;107m%s\x1b[0m\n", row)
	}
}

func pairCertificate(ip netip.Addr, deadline time.Time) (tls.Certificate, error) {
	key, err := ecdsa.GenerateKey(elliptic.P256(), rand.Reader)
	if err != nil {
		return tls.Certificate{}, err
	}
	serial := new(big.Int).SetBytes(randBytes(16))
	serial.SetBit(serial, 127, 1)
	template := &x509.Certificate{
		SerialNumber: serial,
		Subject:      pkix.Name{CommonName: "Gizlet AI Setup"},
		NotBefore:    time.Now().Add(-5 * time.Minute),
		NotAfter:     deadline,
		IPAddresses:  []net.IP{ip.AsSlice()},
		KeyUsage:     x509.KeyUsageDigitalSignature,
		ExtKeyUsage:  []x509.ExtKeyUsage{x509.ExtKeyUsageServerAuth},
	}
	leaf, err := x509.CreateCertificate(rand.Reader, template, template, &key.PublicKey, key)
	if err != nil {
		return tls.Certificate{}, err
	}
	return tls.Certificate{Certificate: [][]byte{leaf}, PrivateKey: key}, nil
}
