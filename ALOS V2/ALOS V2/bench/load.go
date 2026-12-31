// Closed-loop: one outstanding request per TCP connection, no pipelining.
package main

import (
	"bytes"
	"crypto/tls"
	"crypto/x509"
	"fmt"
	"net"
	"os"
	"strconv"
	"time"
)

type sample struct {
	buckets [100001]int64
	n       int64
}

func (s *sample) percentile(p int64) int {
	left := (s.n*p + 99) / 100
	for i, v := range s.buckets {
		left -= v
		if left <= 0 {
			return i
		}
	}
	panic("no samples")
}
func main() {
	n, _ := strconv.Atoi(os.Args[2])
	seconds, _ := strconv.Atoi(os.Args[3])
	if n <= 0 || seconds <= 0 {
		panic("usage: load text|json connections seconds")
	}
	var cfg *tls.Config
	if cert := os.Getenv("AK_CERT"); cert != "" {
		roots := x509.NewCertPool()
		pem, err := os.ReadFile(cert)
		if err != nil || !roots.AppendCertsFromPEM(pem) {
			panic("invalid TLS test certificate")
		}
		cfg = &tls.Config{RootCAs: roots, ServerName: "localhost", MinVersion: tls.VersionTLS13, MaxVersion: tls.VersionTLS13, NextProtos: []string{"http/1.1"}}
	}
	ready := make(chan bool, n)
	start := make(chan struct{})
	results := make(chan *sample, n)
	var begin, end time.Time
	for i := 0; i < n; i++ {
		go func(id int) {
			conn, err := net.DialTimeout("tcp", "127.0.0.1:18191", 2*time.Second)
			if err != nil {
				panic(err)
			}
			if cfg != nil {
				conn.SetDeadline(time.Now().Add(5 * time.Second))
				secure := tls.Client(conn, cfg)
				if err := secure.Handshake(); err != nil {
					panic(err)
				}
				state := secure.ConnectionState()
				if state.Version != tls.VersionTLS13 || state.NegotiatedProtocol != "http/1.1" {
					panic("protocol mismatch")
				}
				conn = secure
			}
			defer conn.Close()
			route, body := "/", "Hello, World!"
			if os.Args[1] == "json" {
				route = fmt.Sprintf("/users/%d", 100000+id)
				body = fmt.Sprintf(`{"id":"%d"}`, 100000+id)
			}
			req := []byte("GET " + route + " HTTP/1.1\r\nHost: localhost\r\n\r\n")
			buf := make([]byte, 4096)
			expected := []byte(body)
			length := []byte(fmt.Sprintf("\r\ncontent-length: %d\r\n", len(body)))
			upper := []byte(fmt.Sprintf("\r\nContent-Length: %d\r\n", len(body)))
			s := new(sample)
			ready <- true
			<-start
			conn.SetDeadline(end.Add(3 * time.Second))
			for {
				t := time.Now()
				if !t.Before(end) {
					break
				}
				if count, err := conn.Write(req); err != nil || count != len(req) {
					panic("write failure")
				}
				total := 0
				for {
					if total == len(buf) {
						panic("response too long")
					}
					count, err := conn.Read(buf[total:])
					if err != nil {
						panic(err)
					}
					total += count
					k := bytes.Index(buf[:total], []byte("\r\n\r\n"))
					if k < 0 || total < k+4+len(expected) {
						continue
					}
					if !bytes.HasPrefix(buf[:total], []byte("HTTP/1.1 200 ")) || (!bytes.Contains(buf[:k+2], length) && !bytes.Contains(buf[:k+2], upper)) || !bytes.Equal(buf[k+4:total], expected) {
						panic(string(buf[:total]))
					}
					break
				}
				now := time.Now()
				if !t.Before(begin) && now.Before(end) {
					s.n++
					s.buckets[min(100000, now.Sub(t).Microseconds())]++
				}
			}
			results <- s
		}(i)
	}
	for range n {
		<-ready
	}
	begin = time.Now().Add(time.Second)
	end = begin.Add(time.Duration(seconds) * time.Second)
	close(start)
	var total sample
	for range n {
		s := <-results
		if s.n == 0 {
			panic("connection stalled")
		}
		total.n += s.n
		for i, v := range s.buckets {
			total.buckets[i] += v
		}
	}
	fmt.Printf("%s,%d,%d,%d,%d,%d\n", os.Args[1], n, seconds, total.n/int64(seconds), total.percentile(50), total.percentile(99))
}
