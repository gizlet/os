package main

import (
	"crypto/rand"
	"encoding/hex"
	"encoding/json"
	"errors"
	"fmt"
	"log"
	"net/http"
	"os"
	"path/filepath"
	"strings"
	"time"
)

const (
	bindAddress = "127.0.0.1:8766"
	statePath   = "/run/gizlet/profile/services/io.gizlet.ai"
	openAIURL   = "https://api.openai.com"
)

type configuration struct {
	Key         string `json:"api_key"`
	ChatModel   string `json:"chat_model"`
	SpeechModel string `json:"speech_model"`
}

func (config configuration) valid() bool {
	return validField(config.Key, 512) && validField(config.ChatModel, 256) && validField(config.SpeechModel, 256)
}

func validField(value string, limit int) bool {
	return len(value) > 0 && len(value) <= limit && strings.IndexFunc(value, func(character rune) bool {
		return character < 33 || character > 126
	}) == -1
}

func secret() string {
	return hex.EncodeToString(randBytes(32))
}

func randBytes(size int) []byte {
	data := make([]byte, size)
	rand.Read(data)
	return data
}

func loadConfig(state string) (configuration, error) {
	var config configuration
	data, err := os.ReadFile(filepath.Join(state, "openai.json"))
	if err != nil {
		return config, err
	}
	if json.Unmarshal(data, &config) != nil || !config.valid() {
		return configuration{}, errors.New("invalid OpenAI configuration")
	}
	return config, nil
}

func saveConfig(state string, config configuration) error {
	data, err := json.Marshal(config)
	if err != nil {
		return err
	}
	temporary, err := os.CreateTemp(state, ".openai-*")
	if err != nil {
		return err
	}
	defer os.Remove(temporary.Name())
	writeErr := temporary.Chmod(0600)
	if writeErr == nil {
		_, writeErr = temporary.Write(data)
	}
	if writeErr == nil {
		writeErr = temporary.Sync()
	}
	if err := errors.Join(writeErr, temporary.Close()); err != nil {
		return err
	}
	if err := os.Rename(temporary.Name(), filepath.Join(state, "openai.json")); err != nil {
		return err
	}
	directory, err := os.Open(state)
	if err != nil {
		return err
	}
	return errors.Join(directory.Sync(), directory.Close())
}

func readToken(state string) (string, error) {
	data, err := os.ReadFile(filepath.Join(state, "token"))
	if err != nil {
		return "", err
	}
	if len(data) != 64 {
		return "", errors.New("invalid local token")
	}
	if _, err := hex.DecodeString(string(data)); err != nil {
		return "", errors.New("invalid local token")
	}
	return string(data), nil
}

func ensureToken(state string) (string, error) {
	token, err := readToken(state)
	if !errors.Is(err, os.ErrNotExist) {
		return token, err
	}
	token = secret()
	temporary, err := os.CreateTemp(state, ".token-*")
	if err != nil {
		return "", err
	}
	defer os.Remove(temporary.Name())
	_, writeErr := temporary.WriteString(token)
	if writeErr == nil {
		writeErr = temporary.Sync()
	}
	if err := errors.Join(writeErr, temporary.Close()); err != nil {
		return "", err
	}
	err = os.Link(temporary.Name(), filepath.Join(state, "token"))
	if errors.Is(err, os.ErrExist) {
		return readToken(state)
	}
	return token, err
}

func run(args []string) error {
	if len(args) == 0 {
		args = []string{"serve"}
	}
	if !((len(args) == 1 && (args[0] == "serve" || args[0] == "token")) || (len(args) == 2 && (args[0] == "pair" || args[0] == "pair-session")) || (len(args) >= 2 && args[0] == "settings")) {
		return errors.New("usage: gizlet-ai [serve | pair DEVICE_IPV4 | token | settings show|set ID VALUE|press ID]")
	}
	state := os.Getenv("GIZLET_STATE_DIR")
	if state == "" {
		state = statePath
	}
	if args[0] == "serve" || args[0] == "settings" {
		if err := os.MkdirAll(state, 0700); err != nil {
			return err
		}
	}
	state, err := filepath.EvalSymlinks(state)
	if err != nil {
		return fmt.Errorf("service state is unavailable: %w", err)
	}
	switch args[0] {
	case "pair":
		return pair(state, args[1])
	case "pair-session":
		return pairInBackground(state, args[1])
	case "settings":
		out, err := runSettings(state, os.Getenv("GIZLET_LANG"), args[1:])
		if err == nil && out != "" {
			fmt.Println(out)
		}
		return err
	case "token":
		token, err := readToken(state)
		if err == nil {
			fmt.Println(token)
		}
		return err
	default:
		token, err := ensureToken(state)
		if err != nil {
			return err
		}
		transport := &http.Transport{
			ForceAttemptHTTP2:     true,
			MaxIdleConnsPerHost:   4,
			IdleConnTimeout:       30 * time.Second,
			TLSHandshakeTimeout:   10 * time.Second,
			ResponseHeaderTimeout: 60 * time.Second,
		}
		server := &http.Server{
			Addr:              bindAddress,
			Handler:           &gateway{state, token, bindAddress, openAIURL, transport, make(chan struct{}, 4)},
			ReadHeaderTimeout: 5 * time.Second,
			ReadTimeout:       15 * time.Second,
			IdleTimeout:       30 * time.Second,
			MaxHeaderBytes:    16 << 10,
		}
		log.Printf("listening on %s", bindAddress)
		return server.ListenAndServe()
	}
}

func main() {
	if err := run(os.Args[1:]); err != nil {
		// The settings program shows the last line of standard error as it is.
		if len(os.Args) > 1 && os.Args[1] == "settings" {
			fmt.Fprintln(os.Stderr, err)
			os.Exit(1)
		}
		log.Fatal(err)
	}
}
