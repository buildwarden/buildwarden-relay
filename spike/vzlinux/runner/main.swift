// vzlinux: boots the two set-ups of the Linux-relay-VM spike (../REPORT.md).
//
// The build link is a datagram socket pair this process creates, as the VZ
// driver does. One end is the build VM's only NIC. The other end is
//   --relay vm    the relay VM's first NIC (its second is on VZ NAT), or
//   --relay host  file descriptor 3 of a relay process this runner starts.
// The device set is the VZ driver's (vz_create_linux_vm, vz_create_macos_vm):
// file-handle NIC first, NAT NIC second, virtio console, entropy device.
//
// usage: vzlinux --relay vm --kernel IMAGE --relay-initrd FILE --relay-cmdline S
//                [--relay-console FILE] [--relay-cpus N]
//        vzlinux --relay host --relay-bin FILE --claim-addr A:P --token T
//                [--relay-log FILE]
//   and  --build linux --kernel IMAGE --build-initrd FILE [--build-cmdline S]
//        --build macos --mac-image DIR      (disk.img, aux-storage,
//                                            hardware-model, machine-id)
//        --build none
//   and  [--build-console FILE] [--build-after FILE] [--tap FILE]
//        [--tap-silence] [--sockbuf driver|large] [--seconds N] [--mac-cpus N] [--mac-mem-gib N]
//
// --build-after FILE holds the build VM back until FILE exists (the bench
// tool writes it once the relay is claimed). --tap FILE puts this process
// between the two ends of the link and logs every frame with its time; it
// adds a copy to each frame, so it is for the link-up runs, never a timed one.
//
// Exit status: 0 the build VM stopped (or, with --build none, the time ran
// out), 2 VZ refused a configuration, 3 a guest errored, 4 timed out.

import Foundation
import Virtualization

setvbuf(stdout, nil, _IOLBF, 0)
let started = Date()

func stamp() -> String { String(format: "%9.3f", Date().timeIntervalSince(started)) }

func log(_ msg: String) { print("vzlinux: \(stamp()) " + msg) }

func fail(_ code: Int32, _ msg: String) -> Never {
    FileHandle.standardError.write(("vzlinux: " + msg + "\n").data(using: .utf8)!)
    exit(code)
}

var args = Array(CommandLine.arguments.dropFirst())
func option(_ name: String) -> String? {
    guard let i = args.firstIndex(of: name), i + 1 < args.count else { return nil }
    let v = args[i + 1]
    args.removeSubrange(i...(i + 1))
    return v
}
func need(_ name: String) -> String {
    guard let v = option(name) else { fail(64, "\(name) is missing") }
    return v
}

let relayKind = need("--relay")
let buildKind = need("--build")
let kernel = option("--kernel")
let relayInitrd = option("--relay-initrd")
let relayCmdline = option("--relay-cmdline") ?? ""
let relayConsole = option("--relay-console")
let relayBin = option("--relay-bin")
let claimAddr = option("--claim-addr")
let token = option("--token")
let relayLog = option("--relay-log")
let buildInitrd = option("--build-initrd")
let buildCmdline = option("--build-cmdline") ?? "console=hvc0"
let buildConsole = option("--build-console")
let buildAfter = option("--build-after")
let macImage = option("--mac-image")
let tapPath = option("--tap")
// --tap-silence: with --tap, drop every frame toward the build VM until the
// build VM has sent one itself, so that it boots on a link with nothing on it.
let tapSilence = args.firstIndex(of: "--tap-silence").map { args.remove(at: $0) } != nil
let sockbuf = option("--sockbuf") ?? "driver"
let seconds = Double(option("--seconds") ?? "600") ?? 600
let relayCPUs = Int(option("--relay-cpus") ?? "1") ?? 1
let macCPUs = Int(option("--mac-cpus") ?? "4") ?? 4
let macMemGiB = UInt64(option("--mac-mem-gib") ?? "8") ?? 8
guard args.isEmpty else { fail(64, "unknown arguments: \(args)") }

// MARK: the build link

func socketPair() -> (Int32, Int32) {
    var pair: [Int32] = [0, 0]
    guard socketpair(AF_UNIX, SOCK_DGRAM, 0, &pair) == 0 else { fail(2, "socketpair failed") }
    for fd in pair {
        // "driver" leaves the buffers as the VZ driver does: the system's
        // defaults. "large" is what Apple's documentation asks for, a receive
        // buffer four times the send buffer.
        if sockbuf == "large" {
            var snd: Int32 = 256 * 1024
            var rcv: Int32 = 1024 * 1024
            setsockopt(fd, SOL_SOCKET, SO_SNDBUF, &snd, socklen_t(MemoryLayout<Int32>.size))
            setsockopt(fd, SOL_SOCKET, SO_RCVBUF, &rcv, socklen_t(MemoryLayout<Int32>.size))
        }
        var got: Int32 = 0
        var len = socklen_t(MemoryLayout<Int32>.size)
        getsockopt(fd, SOL_SOCKET, SO_SNDBUF, &got, &len)
        var gotR: Int32 = 0
        getsockopt(fd, SOL_SOCKET, SO_RCVBUF, &gotR, &len)
        log("link socket fd \(fd): SO_SNDBUF \(got), SO_RCVBUF \(gotR) (\(sockbuf))")
    }
    return (pair[0], pair[1])
}

// One line for a frame: what a reader of the tap log wants to see of it.
func describe(_ f: [UInt8]) -> String {
    guard f.count >= 14 else { return "runt \(f.count)" }
    func mac(_ o: Int) -> String { f[o..<o + 6].map { String(format: "%02x", $0) }.joined(separator: ":") }
    func ip(_ o: Int) -> String { f[o..<o + 4].map { String($0) }.joined(separator: ".") }
    let type = UInt16(f[12]) << 8 | UInt16(f[13])
    var s = "\(mac(6)) > \(mac(0)) "
    switch type {
    case 0x0806 where f.count >= 42:
        let op = f[21]
        let gratuitous = ip(28) == ip(38)
        s += "ARP \(op == 1 ? "request" : "reply")\(gratuitous ? " (gratuitous)" : "") sender \(ip(28)) target \(ip(38))"
    case 0x0800 where f.count >= 34:
        let ihl = Int(f[14] & 0x0f) * 4
        let proto = f[23]
        let l4 = 14 + ihl
        s += "IPv4 \(ip(26)) > \(ip(30)) "
        if proto == 17, f.count >= l4 + 8 {
            let sp = Int(f[l4]) << 8 | Int(f[l4 + 1])
            let dp = Int(f[l4 + 2]) << 8 | Int(f[l4 + 3])
            s += "UDP \(sp) > \(dp)"
            if (sp == 67 || sp == 68), f.count > l4 + 8 + 240 {
                // The DHCP message type, option 53.
                var o = l4 + 8 + 240
                let names = [1: "DISCOVER", 2: "OFFER", 3: "REQUEST", 4: "DECLINE", 5: "ACK", 6: "NAK", 7: "RELEASE", 8: "INFORM"]
                while o + 2 < f.count, f[o] != 255 {
                    if f[o] == 0 { o += 1; continue }
                    if f[o] == 53 { s += " DHCP " + (names[Int(f[o + 2])] ?? "type \(f[o + 2])"); break }
                    o += 2 + Int(f[o + 1])
                }
            }
        } else if proto == 6, f.count >= l4 + 14 {
            let sp = Int(f[l4]) << 8 | Int(f[l4 + 1])
            let dp = Int(f[l4 + 2]) << 8 | Int(f[l4 + 3])
            let fl = f[l4 + 13]
            var flags = ""
            if fl & 2 != 0 { flags += "S" }
            if fl & 16 != 0 { flags += "A" }
            if fl & 1 != 0 { flags += "F" }
            if fl & 4 != 0 { flags += "R" }
            s += "TCP \(sp) > \(dp) [\(flags)]"
        } else if proto == 1 {
            s += "ICMP"
        } else {
            s += "proto \(proto)"
        }
    case 0x86dd:
        s += "IPv6"
    default:
        s += String(format: "ethertype 0x%04x", type)
    }
    return s + " len \(f.count)"
}

// Whether the build VM has sent a frame yet (--tap-silence).
nonisolated(unsafe) var buildSpoke = false

// The tap: frames read from one socket are logged and written to the other.
func pump(from: Int32, to: Int32, name: String, out: FileHandle, lock: NSLock) {
    Thread.detachNewThread {
        var buf = [UInt8](repeating: 0, count: 65536)
        var n = 0
        while true {
            let got = recv(from, &buf, buf.count, 0)
            if got <= 0 { break }
            n += 1
            // The first 200 frames each way, and every ARP and DHCP frame after.
            var line = describe(Array(buf[0..<got]))
            if name == "build>relay" { buildSpoke = true }
            let drop = tapSilence && name == "relay>build" && !buildSpoke
            if drop { line += " (DROPPED: the build VM has sent nothing yet)" }
            if drop || n <= 200 || line.contains("ARP") || line.contains("DHCP") {
                lock.lock()
                out.write("\(stamp()) \(name) #\(n) \(line)\n".data(using: .utf8)!)
                lock.unlock()
            }
            if !drop { _ = send(to, &buf, got, 0) }
        }
    }
}

// relayEnd is what the relay holds, buildEnd what the build VM holds.
var relayEnd: Int32
var buildEnd: Int32
if let tapPath {
    let (r, tr) = socketPair()
    let (tb, b) = socketPair()
    FileManager.default.createFile(atPath: tapPath, contents: nil)
    let out = FileHandle(forWritingAtPath: tapPath)!
    let lock = NSLock()
    pump(from: tr, to: tb, name: "relay>build", out: out, lock: lock)
    pump(from: tb, to: tr, name: "build>relay", out: out, lock: lock)
    (relayEnd, buildEnd) = (r, b)
    log("tap on the build link, to \(tapPath)")
} else {
    (relayEnd, buildEnd) = socketPair()
}

// MARK: the machines

func linkNIC(_ fd: Int32) -> VZVirtioNetworkDeviceConfiguration {
    let net = VZVirtioNetworkDeviceConfiguration()
    net.attachment = VZFileHandleNetworkDeviceAttachment(
        fileHandle: FileHandle(fileDescriptor: fd, closeOnDealloc: false))
    return net
}

func natNIC() -> VZVirtioNetworkDeviceConfiguration {
    let net = VZVirtioNetworkDeviceConfiguration()
    net.attachment = VZNATNetworkDeviceAttachment()
    return net
}

func consolePort(_ path: String?) -> VZVirtioConsoleDeviceSerialPortConfiguration {
    let out: FileHandle
    if let path {
        FileManager.default.createFile(atPath: path, contents: nil)
        out = FileHandle(forWritingAtPath: path)!
    } else {
        out = FileHandle.standardOutput
    }
    let serial = VZVirtioConsoleDeviceSerialPortConfiguration()
    serial.attachment = VZFileHandleSerialPortAttachment(
        fileHandleForReading: FileHandle(forReadingAtPath: "/dev/null"), fileHandleForWriting: out)
    return serial
}

func checked(_ config: VZVirtualMachineConfiguration, _ name: String) -> VZVirtualMachineConfiguration {
    do { try config.validate() } catch { fail(2, "\(name): configuration refused: \(error)") }
    return config
}

// A Linux VM, with one CPU as the benchmark's VMs have unless --relay-cpus
// says otherwise for the relay.
func linuxMachine(
    name: String, initrd: String, cmdline: String, console: String?,
    nics: [VZVirtioNetworkDeviceConfiguration], cpus: Int = 1
) -> VZVirtualMachineConfiguration {
    guard let kernel else { fail(64, "--kernel is missing") }
    let boot = VZLinuxBootLoader(kernelURL: URL(fileURLWithPath: kernel))
    boot.initialRamdiskURL = URL(fileURLWithPath: initrd)
    boot.commandLine = cmdline
    let config = VZVirtualMachineConfiguration()
    config.bootLoader = boot
    config.cpuCount = cpus
    config.memorySize = 512 * 1024 * 1024
    config.serialPorts = [consolePort(console)]
    config.networkDevices = nics
    config.entropyDevices = [VZVirtioEntropyDeviceConfiguration()]
    return checked(config, name)
}

// The macOS build guest, with the VZ driver's device set
// (vz_create_macos_vm): the platform, the disk, the link NIC, and nothing else.
func macMachine(image: String) -> VZVirtualMachineConfiguration {
    func data(_ file: String) -> Data {
        guard let d = FileManager.default.contents(atPath: image + "/" + file) else {
            fail(2, "cannot read \(image)/\(file)")
        }
        return d
    }
    guard let model = VZMacHardwareModel(dataRepresentation: data("hardware-model")) else {
        fail(2, "invalid hardware model")
    }
    guard let id = VZMacMachineIdentifier(dataRepresentation: data("machine-id")) else {
        fail(2, "invalid machine identifier")
    }
    let platform = VZMacPlatformConfiguration()
    platform.hardwareModel = model
    platform.machineIdentifier = id
    platform.auxiliaryStorage = VZMacAuxiliaryStorage(url: URL(fileURLWithPath: image + "/aux-storage"))
    let config = VZVirtualMachineConfiguration()
    config.platform = platform
    config.bootLoader = VZMacOSBootLoader()
    config.cpuCount = macCPUs
    config.memorySize = macMemGiB * 1024 * 1024 * 1024
    do {
        let disk = try VZDiskImageStorageDeviceAttachment(
            url: URL(fileURLWithPath: image + "/disk.img"), readOnly: false)
        config.storageDevices = [VZVirtioBlockDeviceConfiguration(attachment: disk)]
    } catch { fail(2, "disk: \(error)") }
    config.networkDevices = [linkNIC(buildEnd)]
    return checked(config, "build")
}

final class Watcher: NSObject, VZVirtualMachineDelegate {
    let name: String
    init(_ name: String) { self.name = name }
    func guestDidStop(_ vm: VZVirtualMachine) {
        log("\(name) stopped")
        if name == "build" {
            // Let the relay log the end of its connections.
            DispatchQueue.main.asyncAfter(deadline: .now() + 3) { exit(0) }
        }
    }
    func virtualMachine(_ vm: VZVirtualMachine, didStopWithError error: Error) {
        fail(3, "\(name) stopped with error: \(error)")
    }
    func virtualMachine(
        _ vm: VZVirtualMachine, networkDevice: VZNetworkDevice,
        attachmentWasDisconnectedWithError error: Error
    ) {
        log("\(name): a network attachment was disconnected: \(error)")
    }
}

var machines: [(String, VZVirtualMachine, Watcher)] = []
func start(_ name: String, _ config: VZVirtualMachineConfiguration) {
    let vm = VZVirtualMachine(configuration: config)
    let watcher = Watcher(name)
    vm.delegate = watcher
    machines.append((name, vm, watcher))
    vm.start { result in
        switch result {
        case .success: log("\(name) started")
        case .failure(let error): fail(2, "\(name) start failed: \(error)")
        }
    }
}

// MARK: the relay

var relayPid: pid_t = 0
switch relayKind {
case "vm":
    guard let relayInitrd else { fail(64, "--relay-initrd is missing") }
    start("relay", linuxMachine(
        name: "relay", initrd: relayInitrd, cmdline: relayCmdline, console: relayConsole,
        nics: [linkNIC(relayEnd), natNIC()], cpus: relayCPUs))
case "host":
    guard let relayBin, let claimAddr, let token else {
        fail(64, "--relay host needs --relay-bin, --claim-addr and --token")
    }
    // The relay gets the link as fd 3 and its log as fd 2, and nothing else
    // of this process's descriptors.
    var actions: posix_spawn_file_actions_t?
    posix_spawn_file_actions_init(&actions)
    posix_spawn_file_actions_adddup2(&actions, relayEnd, 3)
    posix_spawn_file_actions_addopen(&actions, 0, "/dev/null", O_RDONLY, 0)
    posix_spawn_file_actions_addopen(&actions, 1, "/dev/null", O_WRONLY, 0)
    if let relayLog {
        posix_spawn_file_actions_addopen(&actions, 2, relayLog, O_WRONLY | O_CREAT | O_TRUNC, 0o644)
    } else {
        posix_spawn_file_actions_adddup2(&actions, 2, 2)
    }
    var attr: posix_spawnattr_t?
    posix_spawnattr_init(&attr)
    posix_spawnattr_setflags(&attr, Int16(POSIX_SPAWN_CLOEXEC_DEFAULT))
    let argv = [relayBin, "--mode=host", "--claim-addr=\(claimAddr)", "--fd=3"]
    var cargv: [UnsafeMutablePointer<CChar>?] = argv.map { strdup($0) } + [nil]
    var cenv: [UnsafeMutablePointer<CChar>?] = [strdup("WARDEN_CLAIM_TOKEN=\(token)"), nil]
    let rc = posix_spawn(&relayPid, relayBin, &actions, &attr, &cargv, &cenv)
    guard rc == 0 else { fail(2, "cannot start \(relayBin): \(String(cString: strerror(rc)))") }
    log("relay process \(relayPid): \(argv.joined(separator: " "))")
    DispatchQueue.global().async {
        var status: Int32 = 0
        waitpid(relayPid, &status, 0)
        log("relay process exited, wait status \(status)")
    }
    atexit { if relayPid > 0 { kill(relayPid, SIGTERM) } }
default:
    fail(64, "--relay \(relayKind): want vm or host")
}

// MARK: the build

func startBuild() {
    switch buildKind {
    case "linux":
        guard let buildInitrd else { fail(64, "--build-initrd is missing") }
        start("build", linuxMachine(
            name: "build", initrd: buildInitrd, cmdline: buildCmdline, console: buildConsole,
            nics: [linkNIC(buildEnd)]))
    case "macos":
        guard let macImage else { fail(64, "--mac-image is missing") }
        start("build", macMachine(image: macImage))
    case "none":
        log("no build VM")
    default:
        fail(64, "--build \(buildKind): want linux, macos or none")
    }
}

if let buildAfter {
    log("the build VM waits for \(buildAfter)")
    func poll() {
        if FileManager.default.fileExists(atPath: buildAfter) {
            log("\(buildAfter) is there: starting the build VM")
            startBuild()
        } else {
            DispatchQueue.main.asyncAfter(deadline: .now() + 0.1) { poll() }
        }
    }
    poll()
} else {
    startBuild()
}

for sig in [SIGTERM, SIGINT] {
    signal(sig, SIG_IGN)
    let src = DispatchSource.makeSignalSource(signal: sig, queue: .main)
    src.setEventHandler {
        log("signal \(sig): stopping")
        exit(buildKind == "none" ? 0 : 4)
    }
    src.resume()
    // Keep the source alive for the life of the process.
    _ = Unmanaged.passRetained(src as AnyObject)
}
DispatchQueue.main.asyncAfter(deadline: .now() + seconds) {
    log("the time ran out after \(Int(seconds)) s")
    exit(buildKind == "none" ? 0 : 4)
}
RunLoop.main.run()
