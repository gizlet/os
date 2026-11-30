package main

import (
	"bytes"
	"context"
	"crypto/subtle"
	"encoding/json"
	"io"
	"net/http"
	"slices"
	"time"
)

type gateway struct {
	state     string
	token     string
	host      string
	upstream  string
	transport http.RoundTripper
	slots     chan struct{}
}

const (
	modelsPath  = "/v1/models"
	chatPath    = "/v1/chat/completions"
	speechPath  = "/v1/audio/speech"
	chatAlias   = "gizlet/chat"
	speechAlias = "gizlet/speech"
	bodyLimit   = 1 << 20
	callTimeout = 3 * time.Minute
)

type modelEntry struct {
	ID      string `json:"id"`
	Object  string `json:"object"`
	Created int    `json:"created"`
	Owner   string `json:"owned_by"`
}

func sendJSON(writer http.ResponseWriter, status int, value any) {
	writer.Header().Set("Content-Type", "application/json")
	writer.WriteHeader(status)
	_ = json.NewEncoder(writer).Encode(value)
}

func fail(writer http.ResponseWriter, status int, kind, message string) {
	sendJSON(writer, status, map[string]any{"error": map[string]string{"type": kind, "message": message}})
}

func (server *gateway) ServeHTTP(writer http.ResponseWriter, request *http.Request) {
	writer.Header().Set("Cache-Control", "no-store")
	if request.Host != server.host {
		fail(writer, http.StatusMisdirectedRequest, "invalid_request_error", "Use the gateway's loopback address.")
		return
	}
	if subtle.ConstantTimeCompare([]byte(request.Header.Get("Authorization")), []byte("Bearer "+server.token)) != 1 {
		writer.Header().Set("WWW-Authenticate", "Bearer")
		fail(writer, http.StatusUnauthorized, "authentication_error", "A valid local access token is required.")
		return
	}
	path := request.URL.EscapedPath()
	if !slices.Contains([]string{modelsPath, chatPath, speechPath}, path) {
		fail(writer, http.StatusNotFound, "invalid_request_error", "This endpoint is unavailable.")
		return
	}
	method := http.MethodPost
	if path == modelsPath {
		method = http.MethodGet
	}
	if request.Method != method {
		writer.Header().Set("Allow", method)
		fail(writer, http.StatusMethodNotAllowed, "invalid_request_error", "This method is unavailable for the endpoint.")
		return
	}
	config, configErr := loadConfig(server.state)
	if path == modelsPath {
		entries := []modelEntry{}
		if configErr == nil {
			entries = append(entries, modelEntry{chatAlias, "model", 0, "gizlet"}, modelEntry{speechAlias, "model", 0, "gizlet"})
		}
		sendJSON(writer, http.StatusOK, map[string]any{"object": "list", "data": entries})
		return
	}
	if configErr != nil {
		fail(writer, http.StatusServiceUnavailable, "configuration_error", "Configure OpenAI with gizlet-ai pair.")
		return
	}
	select {
	case server.slots <- struct{}{}:
		defer func() { <-server.slots }()
	default:
		fail(writer, http.StatusTooManyRequests, "rate_limit_error", "The gateway is busy.")
		return
	}
	server.forward(writer, request, path, config)
}

func (server *gateway) forward(writer http.ResponseWriter, request *http.Request, path string, config configuration) {
	body, err := io.ReadAll(http.MaxBytesReader(writer, request.Body, bodyLimit))
	if err != nil {
		fail(writer, http.StatusBadRequest, "invalid_request_error", "The request body is unreadable or exceeds 1 MiB.")
		return
	}
	var payload map[string]json.RawMessage
	var model string
	if json.Unmarshal(body, &payload) != nil || json.Unmarshal(payload["model"], &model) != nil {
		fail(writer, http.StatusBadRequest, "invalid_request_error", "A JSON body with a model is required.")
		return
	}
	alias, upstreamModel := chatAlias, config.ChatModel
	if path == speechPath {
		alias, upstreamModel = speechAlias, config.SpeechModel
	}
	if model != alias {
		fail(writer, http.StatusNotFound, "invalid_request_error", "This model is unavailable for the endpoint.")
		return
	}
	payload["model"], _ = json.Marshal(upstreamModel)
	body, _ = json.Marshal(payload)
	ctx, cancel := context.WithTimeout(request.Context(), callTimeout)
	defer cancel()
	controller := http.NewResponseController(writer)
	_ = controller.SetWriteDeadline(time.Now().Add(callTimeout))
	outgoing, err := http.NewRequestWithContext(ctx, http.MethodPost, server.upstream+path, bytes.NewReader(body))
	if err != nil {
		fail(writer, http.StatusBadGateway, "upstream_error", "The upstream request could not be created.")
		return
	}
	outgoing.Header.Set("Authorization", "Bearer "+config.Key)
	outgoing.Header.Set("Content-Type", "application/json")
	outgoing.Header.Set("Accept", request.Header.Get("Accept"))
	response, err := server.transport.RoundTrip(outgoing)
	if err != nil {
		fail(writer, http.StatusBadGateway, "upstream_error", "Could not reach OpenAI.")
		return
	}
	defer response.Body.Close()
	if response.StatusCode == http.StatusUnauthorized || response.StatusCode == http.StatusForbidden {
		fail(writer, response.StatusCode, "upstream_authentication_error", "OpenAI rejected the configured credentials or permissions.")
		return
	}
	if response.StatusCode >= 300 && response.StatusCode < 400 {
		fail(writer, http.StatusBadGateway, "upstream_error", "OpenAI returned an unexpected redirect.")
		return
	}
	for _, key := range []string{"Content-Type", "Content-Length", "Retry-After", "X-Request-Id"} {
		if value := response.Header.Get(key); value != "" {
			writer.Header().Set(key, value)
		}
	}
	writer.WriteHeader(response.StatusCode)
	if controller.Flush() == nil {
		if _, err := io.CopyBuffer(flushingWriter{writer, controller}, response.Body, make([]byte, 8<<10)); err != nil {
			panic(http.ErrAbortHandler)
		}
	}
}

type flushingWriter struct {
	writer     io.Writer
	controller *http.ResponseController
}

func (stream flushingWriter) Write(data []byte) (int, error) {
	count, err := stream.writer.Write(data)
	if err != nil {
		return count, err
	}
	return count, stream.controller.Flush()
}
