#pragma once
#include "RdpTarget.h"
#include "SshHostKeyStore.h"
#include "RemoteFiles.h"
#include "TunnelRoute.h"
#include "remotemanager-core/src/ssh.rs.h"
#include <QObject>
#include <QByteArray>
#include <QList>
#include <QPointer>
#include <memory>
#include <optional>

// Runs one session by target.protocol: a terminal over SSH, WinRM, Telnet, raw TCP or a serial port, which
// the core presents as the same kind of byte stream, or the files of an SFTP or FTP server.
class SshWorker final : public QObject {
    Q_OBJECT
public:
    enum class Phase { Resolving, Connecting, Handshaking, WaitingTrust, Authenticating, Opening, Connected, Disconnected, Cancelled, Failed };
    Q_ENUM(Phase)
    // Telnet, raw TCP and serial ports take no authentication; the others need it.
    // A nonempty command runs without a PTY instead of an interactive shell.
    // With `tunnel`, an SSH session opens no terminal: once connected, route() leads through it.
    SshWorker(SessionTarget target, std::optional<rust::Box<rm::ssh::Authentication>> authentication, quint64 generation, QObject* parent = nullptr, const QString& command = {},
              const TunnelRoute& via = {}, bool tunnel = false);
    ~SshWorker() override;
    Phase phase() const { return phase_; }
    quint64 generation() const { return generation_; }
    bool input(const QByteArray& bytes, quint64 generation, QString* error = nullptr);
    bool sendBreak(quint64 generation); // serial ports only
    // The names of the serial ports that this computer has now.
    static QStringList serialPorts();
    // SFTP and FTP. Returns the request's ID, or 0. Its events carry the same ID.
    quint64 requestFile(const RemoteFileRequest& request, quint64 generation);
    void cancelFile(quint64 id, quint64 generation);
    // The name for a server's file on this computer; empty when it cannot have one.
    static QString localFileName(const QString& name);
    bool resize(quint16 rows, quint16 columns, quint64 generation);
    bool answerHost(const QString& request, quint64 generation, bool allowed);
    TunnelRoute route() const;
    void stop();
    static int activeWorkers();
signals:
    // GUI delivery only. Byte consumers must parse directly, not queue another copy.
    void output(QByteArray bytes, quint64 generation);
    void phaseChanged(SshWorker::Phase phase, QString error, quint64 generation);
    void hostKey(QString request, SshHostKey key, quint64 generation);
    void fileEvent(const RemoteFileEvent& event, quint64 generation);
    // A WinRM or FTP server's certificate (DER) and the ones it sent after it. Answer with answerHost().
    void hostCertificate(QString request, QByteArray certificate, QList<QByteArray> chain, quint64 generation);
    // Native thread has been joined off GUI and retained output has been drained.
    void finished(quint64 generation);
private:
    struct State;
    static void drain(const std::shared_ptr<State>& state, const QPointer<SshWorker>& owner);
    void abortLookup();
    std::shared_ptr<State> state_;
    const quint64 generation_;
    Phase phase_ = Phase::Resolving;
    int lookup_ = -1;
    quint64 fileRequests_ = 0;
};
