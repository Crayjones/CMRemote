#pragma once
#include <QDir>
#include <QFile>
#include <QJsonObject>
#include <QProcess>
#include <QRegularExpression>
#include <QStandardPaths>
#include <QTcpServer>
#include <QTemporaryDir>
#include <QTest>
#include <QTimer>
#include <QPushButton>
#include "SshHostKeyDialog.h"

// Answers every question about a server key while it exists: once, always or cancel.
class KeyAnswers {
public:
    explicit KeyAnswers(const char* button = "sshTrustOnce") {
        QObject::connect(&timer_, &QTimer::timeout, &timer_, [this, button] {
            for (auto* widget : QApplication::topLevelWidgets()) if (auto* dialog = qobject_cast<SshHostKeyDialog*>(widget); dialog && dialog->isVisible()) {
                texts << dialog->text(); dialog->findChild<QPushButton*>(button)->click(); return;
            }
        });
        timer_.start(10);
    }
    QStringList texts;
private:
    QTimer timer_;
};
// The system's OpenSSH server, run by this user on a loopback port with keys and settings from a
// temporary folder.
class SshServer {
public:
    explicit SshServer(const QString& folder) : directory_(folder) {}
    // permitted: the only address that may be reached through it, if any.
    bool start(const QString& permitted = {}) {
        const auto sshd = QStandardPaths::findExecutable("sshd", {"/usr/sbin"}), keygen = QStandardPaths::findExecutable("ssh-keygen");
        if (sshd.isEmpty() || keygen.isEmpty() || !directory_.isValid()) return false;
        for (const auto* name : {"host", "user"}) if (QProcess::execute(keygen, {"-q", "-t", "ed25519", "-N", "", "-f", path(name)}) != 0) return false;
        { QTcpServer unused; if (!unused.listen(QHostAddress::LocalHost)) return false; port = unused.serverPort(); }
        QFile config(path("config")); if (!config.open(QIODevice::WriteOnly)) return false;
        config.write(QString("Port %1\nListenAddress 127.0.0.1\nHostKey \"%2\"\nPidFile none\nAuthorizedKeysFile \"%3\"\nStrictModes no\nUsePAM no\nPasswordAuthentication no\n"
            "KbdInteractiveAuthentication no\nPerSourcePenalties no\nLogLevel DEBUG1\nSubsystem sftp internal-sftp\nPermitOpen %4\n").arg(port).arg(path("host"), path("user.pub"), permitted.isEmpty() ? "any" : permitted).toUtf8());
        config.close(); process_.setProcessChannelMode(QProcess::MergedChannels); process_.start(sshd, {"-D", "-e", "-f", path("config")});
        return QTest::qWaitFor([this] { log += process_.readAll(); return log.contains("Server listening"); }, 5000);
    }
    // Ends the sessions it carries as well: each runs in processes of its own.
    void kill() {
        if (process_.processId() <= 0) return; // process 0 would mean this test and its group
        QStringList ids{QString::number(process_.processId())};
        for (qsizetype i = 0; i < ids.size(); ++i) { QProcess children; children.start("pgrep", {"-P", ids[i]}); children.waitForFinished(); for (const auto& id : children.readAll().split('\n')) if (!id.isEmpty()) ids << QString::fromLatin1(id); }
        QProcess::execute("kill", QStringList{"-KILL"} + ids); process_.waitForFinished();
    }
    QString key() const { return path("user"); }
    // The public part of its host key, or of another key.
    QByteArray publicKey(const QString& name = "host") const { QFile file(path(name + ".pub")); return file.open(QIODevice::ReadOnly) ? QByteArray::fromBase64(file.readAll().split(' ').value(1)) : QByteArray(); }
    bool sawSignIn() { log += process_.readAll(); return log.contains("userauth-request"); }
    // How many connections it was asked to open to this port.
    int opened(quint16 to) { log += process_.readAll(); return int(QString::fromUtf8(log).count(QRegularExpression(QString("target 127\\.0\\.0\\.1 port %1\\b").arg(to)))); }
    QJsonObject settings() const { return {{"protocol", "ssh"}, {"host", "127.0.0.1"}, {"port", port}, {"username", QDir::home().dirName()}, {"ssh_auth", "private_key"}, {"ssh_key_path", key()}}; }
    ~SshServer() { process_.terminate(); process_.waitForFinished(3000); }
    quint16 port = 0; QByteArray log;
private:
    QString path(const QString& name) const { return directory_.filePath(name); }
    QTemporaryDir directory_;
    QProcess process_;
};
