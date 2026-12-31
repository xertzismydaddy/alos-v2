// Verified, closed-loop HTTP/2 workload. Requires Go 1.26 or newer.
package main

import (
	"bytes"
	"context"
	"crypto/tls"
	"crypto/x509"
	"fmt"
	"io"
	"net/http"
	"os"
	"strconv"
	"time"
)

type histogram struct {
	bins [100001]int64
	n    int64
}

func (h *histogram) percentile(p int64) int {
	left := (h.n*p + 99) / 100
	for i, v := range h.bins {
		left -= v
		if left <= 0 {
			return i
		}
	}
	panic("empty histogram")
}
func main() {
	conns, _ := strconv.Atoi(os.Args[2])
	seconds, _ := strconv.Atoi(os.Args[3])
	streams, _ := strconv.Atoi(os.Getenv("STREAMS"))
	if conns < 1 || seconds < 1 || streams < 1 || streams > 64 {
		panic("invalid load parameters")
	}
	pem, err := os.ReadFile(os.Getenv("AK_CERT"))
	roots := x509.NewCertPool()
	if err != nil || !roots.AppendCertsFromPEM(pem) {
		panic("missing test certificate")
	}
	proto := new(http.Protocols)
	proto.SetHTTP2(true)
	tr := &http.Transport{Protocols: proto, DisableCompression: true, TLSClientConfig: &tls.Config{
		ServerName: "localhost", RootCAs: roots, MinVersion: tls.VersionTLS13, MaxVersion: tls.VersionTLS13,
	}}
	n := conns * streams
	ready := make(chan bool, n)
	results := make(chan *histogram, n)
	start := make(chan struct{})
	var begin, end time.Time
	setup, cancel := context.WithTimeout(context.Background(), 15*time.Second)
	defer cancel()
	for i := range conns {
		conn, err := tr.NewClientConn(setup, "https", "127.0.0.1:18191")
		if err != nil {
			panic(err)
		}
		defer conn.Close()
		for j := range streams {
			go func(id int) {
				path, body := "/", "Hello, World!"
				if os.Args[1] == "json" {
					path = fmt.Sprintf("/users/%d", 100000+id)
					body = fmt.Sprintf(`{"id":"%d"}`, 100000+id)
				}
				want := []byte(body)
				hist := new(histogram)
				ready <- true
				<-start
				ctx, cancel := context.WithDeadline(context.Background(), end.Add(4*time.Second))
				defer cancel()
				for {
					t := time.Now()
					if !t.Before(end) {
						break
					}
					req, err := http.NewRequestWithContext(ctx, "GET", "https://localhost"+path, nil)
					if err != nil {
						panic(err)
					}
					resp, err := conn.RoundTrip(req)
					if err != nil {
						panic(err)
					}
					buf, err := io.ReadAll(io.LimitReader(resp.Body, 4096))
					resp.Body.Close()
					if err != nil || resp.StatusCode != 200 || resp.ProtoMajor != 2 || resp.TLS == nil || resp.TLS.Version != tls.VersionTLS13 || resp.TLS.NegotiatedProtocol != "h2" || len(resp.TLS.VerifiedChains) == 0 || !bytes.Equal(buf, want) {
						panic(fmt.Sprintf("validation failure %v %s %d %q", err, resp.Proto, resp.StatusCode, buf))
					}
					now := time.Now()
					if !t.Before(begin) && now.Before(end) {
						hist.n++
						hist.bins[min(now.Sub(t).Microseconds(), 100000)]++
					}
				}
				results <- hist
			}(i*streams + j)
		}
	}
	for range n {
		<-ready
	}
	begin = time.Now().Add(time.Second)
	end = begin.Add(time.Duration(seconds) * time.Second)
	close(start)
	var total histogram
	for range n {
		h := <-results
		if h.n == 0 {
			panic("stream stalled")
		}
		total.n += h.n
		for i, v := range h.bins {
			total.bins[i] += v
		}
	}
	fmt.Printf("%s,%d,%d,%d,%d,%d,%d\n", os.Args[1], conns, seconds, total.n/int64(seconds), total.percentile(50), total.percentile(99), streams)
}
