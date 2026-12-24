// drivedeck-tailnet: the way to a Nextcloud that's only on Tailscale, for DriveDeck and DriveDeck Photos
// alone. It joins the person's Tailscale as a device of its own, without root and without a network
// device, so nothing else on the computer gets in, and the computer's network stays as it is.
//
// The apps talk to it through a socket file that only this person can open. One of these runs for all of
// them; it ends by itself when nobody has needed it for a while. See PROTOCOL.md.
package main

import (
	"flag"
	"fmt"
	"log"
	"net"
	"os"
	"os/signal"
	"path/filepath"
	"runtime/debug"
	"syscall"
	"time"

	"tailscale.com/feature/buildfeatures"
)

func main() {
	log.SetFlags(0)
	if buildfeatures.HasLogTail {
		// (Tailscale's library sends what it does to its makers. Nobody agreed to that here.)
		log.Fatal("built without the tags of tailnet/build.sh")
	}
	dir := flag.String("dir", "", "the private folder that this device's keys are kept in")
	sock := flag.String("socket", "", "the socket file to answer at")
	name := flag.String("name", "", "what the device is called in Tailscale")
	idle := flag.Duration("idle", 10*time.Minute, "end when nobody needed it for that long")
	control := flag.String("control", "", "another control server than Tailscale's own (Headscale)")
	noisy := flag.Bool("noisy", false, "say what Tailscale's library is doing")
	flag.Parse()
	if *dir == "" || *sock == "" {
		log.Fatal("--dir and --socket are needed")
	}
	// (whatever it writes is for this person alone)
	syscall.Umask(0o077)
	if os.Getenv("GOMEMLIMIT") == "" {
		debug.SetMemoryLimit(96 << 20)
	}
	if os.Getenv("GOGC") == "" {
		debug.SetGCPercent(50)
	}
	for _, d := range []string{*dir, filepath.Dir(*sock)} {
		if err := private(d); err != nil {
			log.Fatal(err)
		}
	}
	// One for each folder of keys: two with the same keys would throw each other out all the time.
	// (The kernel lets go of the lock however this ends.)
	lock, err := os.OpenFile(filepath.Join(*dir, "lock"), os.O_CREATE|os.O_RDWR, 0o600)
	if err != nil {
		log.Fatal(err)
	}
	// (one that's just ending still has it for a moment)
	for n := 0; syscall.Flock(int(lock.Fd()), syscall.LOCK_EX|syscall.LOCK_NB) != nil; n++ {
		if c, err := net.Dial("unix", *sock); err == nil {
			c.Close()
			log.Print("already running")
			return
		} else if n > 100 {
			log.Fatal("another one has the lock and doesn't answer")
		}
		time.Sleep(100 * time.Millisecond)
	}
	// (what's there now is of one that's gone: this one has the lock)
	os.Remove(*sock)
	ln, err := net.Listen("unix", *sock)
	if err != nil {
		log.Fatal(err)
	}
	h := newHelper(*dir, *name, *control, *noisy)
	go h.serve(ln.(*net.UnixListener))

	stop := make(chan os.Signal, 1)
	signal.Notify(stop, syscall.SIGTERM, syscall.SIGINT, syscall.SIGHUP)
	look := time.NewTicker(min(*idle/4, 30*time.Second))
	for {
		select {
		case <-stop:
			ln.Close()
			h.close()
			return
		case <-look.C:
			if h.unused(*idle) {
				// (whoever comes now finds no socket and starts the next one, which waits for the lock)
				ln.Close()
				// (and whoever came in just before is served)
				for h.busy.Load() > 0 {
					time.Sleep(100 * time.Millisecond)
				}
				h.close()
				return
			}
		}
	}
}

// private makes a folder that only this person can look into, or says why it isn't one.
func private(dir string) error {
	if err := os.MkdirAll(dir, 0o700); err != nil {
		return err
	}
	st, err := os.Lstat(dir)
	if err != nil {
		return err
	}
	if s, ok := st.Sys().(*syscall.Stat_t); !st.IsDir() || !ok || int(s.Uid) != os.Getuid() {
		return fmt.Errorf("%s isn't a folder of this person's", dir)
	}
	if st.Mode().Perm()&0o077 != 0 {
		return os.Chmod(dir, 0o700)
	}
	return nil
}
