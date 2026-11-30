package main

import (
	"bufio"
	"encoding/json"
	"fmt"
	"io"
	"net/http"
	"net/http/httptest"
	"net/url"
	"os"
	"path/filepath"
	"slices"
	"strings"
	"testing"
	"time"
)

func TestGateway(t *testing.T) {
	state := t.TempDir()
	token, err := ensureToken(state)
	if err != nil {
		t.Fatal(err)
	}
	continued := make(chan struct{})
	upstream := httptest.NewServer(http.HandlerFunc(func(writer http.ResponseWriter, request *http.Request) {
		if request.Header.Get("Authorization") != "Bearer upstream-key" {
			http.Error(writer, "secret upstream-key", http.StatusUnauthorized)
			return
		}
		switch request.URL.Path {
		case chatPath:
			var body struct {
				Model    string `json:"model"`
				Messages []struct {
					Content string `json:"content"`
				} `json:"messages"`
				Stream bool `json:"stream"`
			}
			if json.NewDecoder(request.Body).Decode(&body) != nil || body.Model != "upstream-chat" ||
				!body.Stream || len(body.Messages) != 1 || body.Messages[0].Content != "hello" {
				http.Error(writer, "unexpected chat request", http.StatusBadRequest)
				return
			}
			writer.Header().Set("Content-Type", "text/event-stream")
			fmt.Fprint(writer, "data: first\n\n")
			_ = http.NewResponseController(writer).Flush()
			select {
			case <-continued:
				fmt.Fprint(writer, "data: [DONE]\n\n")
			case <-request.Context().Done():
			}
		case speechPath:
			var body map[string]string
			if json.NewDecoder(request.Body).Decode(&body) != nil || body["model"] != "upstream-speech" ||
				body["voice"] != "alloy" || body["response_format"] != "wav" {
				http.Error(writer, "unexpected speech request", http.StatusBadRequest)
				return
			}
			writer.Header().Set("Content-Type", "audio/wav")
			writer.Header().Set("Content-Length", "5")
			_, _ = writer.Write([]byte{0, 1, 2, 255, 0})
		default:
			t.Error("unexpected upstream endpoint")
		}
	}))
	defer upstream.Close()
	handler := &gateway{state, token, "test", upstream.URL, upstream.Client().Transport, make(chan struct{}, 4)}
	server := httptest.NewServer(handler)
	defer server.Close()
	server.Client().Timeout = 3 * time.Second
	request := func(method, path, body, auth string) *http.Response {
		outgoing, err := http.NewRequestWithContext(t.Context(), method, server.URL+path, strings.NewReader(body))
		if err != nil {
			t.Fatal(err)
		}
		outgoing.Host = "test"
		outgoing.Header.Set("Authorization", "Bearer "+auth)
		incoming, err := server.Client().Do(outgoing)
		if err != nil {
			t.Fatal(err)
		}
		t.Cleanup(func() { _ = incoming.Body.Close() })
		return incoming
	}
	if response := request("GET", modelsPath, "", "upstream-key"); response.StatusCode != 401 {
		t.Fatalf("upstream credentials authenticated locally: %s", response.Status)
	}
	if response := request("POST", chatPath, `{}`, token); response.StatusCode != 503 {
		t.Fatalf("unconfigured chat: %s", response.Status)
	}
	config := configuration{"upstream-key", "upstream-chat", "upstream-speech"}
	if err := saveConfig(state, config); err != nil {
		t.Fatal(err)
	}
	response := request("GET", modelsPath, "", token)
	var models struct{ Data []modelEntry }
	if json.NewDecoder(response.Body).Decode(&models) != nil || len(models.Data) != 2 ||
		models.Data[0].ID != chatAlias || models.Data[1].ID != speechAlias {
		t.Fatalf("unexpected model list: %+v", models)
	}
	if response := request("POST", speechPath, `{"model":"gizlet/chat"}`, token); response.StatusCode != 404 {
		t.Fatalf("wrong capability routed upstream: %s", response.Status)
	}
	response = request("POST", chatPath, `{"model":"gizlet/chat","stream":true,"messages":[{"content":"hello"}]}`, token)
	defer response.Body.Close()
	stream := bufio.NewReader(response.Body)
	if first, err := stream.ReadString('\n'); err != nil || first != "data: first\n" {
		close(continued)
		t.Fatalf("first event unavailable: %q %v", first, err)
	}
	close(continued)
	if rest, err := io.ReadAll(stream); err != nil || !strings.Contains(string(rest), "data: [DONE]") {
		t.Fatalf("incomplete event stream: %q %v", rest, err)
	}
	speech := `{"model":"gizlet/speech","voice":"alloy","input":"hello","response_format":"wav"}`
	response = request("POST", speechPath, speech, token)
	if audio, err := io.ReadAll(response.Body); err != nil || !slices.Equal(audio, []byte{0, 1, 2, 255, 0}) {
		t.Fatalf("invalid audio bytes: %v %v", audio, err)
	}
	config.Key = "bad-key"
	if err := saveConfig(state, config); err != nil {
		t.Fatal(err)
	}
	response = request("POST", speechPath, speech, token)
	failure, err := io.ReadAll(response.Body)
	if err != nil || response.StatusCode != 401 || strings.Contains(string(failure), "upstream-key") {
		t.Fatalf("unexpected authentication error: %s %q %v", response.Status, failure, err)
	}
}

func TestPairSavesOnce(t *testing.T) {
	state := t.TempDir()
	session := &pairing{state: state, host: "device", path: "/nonce", deadline: time.Now().Add(pairingDuration), done: make(chan struct{})}
	form := url.Values{"api_key": {"test"}, "chat_model": {"chat"}, "speech_model": {"speech"}}
	post := func(origin, path string) int {
		request := httptest.NewRequest("POST", "https://device"+path, strings.NewReader(form.Encode()))
		request.Header.Set("Origin", origin)
		request.Header.Set("Content-Type", "application/x-www-form-urlencoded")
		response := httptest.NewRecorder()
		session.ServeHTTP(response, request)
		return response.Code
	}
	if post("https://other", "/nonce") != 403 || post("https://device", "/wrong") != 404 {
		t.Fatal("pair accepted a cross-origin or unpaired request")
	}
	if post("https://device", "/nonce") != 200 || post("https://device", "/nonce") != 410 {
		t.Fatal("pair did not accept exactly one save")
	}
	if config, err := loadConfig(state); err != nil || config != (configuration{"test", "chat", "speech"}) {
		t.Fatalf("saved configuration failed to reload: %v", err)
	}
	info, err := os.Stat(filepath.Join(state, "openai.json"))
	if err != nil || info.Mode().Perm() != 0600 {
		t.Fatalf("invalid configuration file permissions: %v", err)
	}
}
