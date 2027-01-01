#include "ConnectionXml.h"
#include "FileBrowser.h"
#include "GridDriver.h"
#include "MainWindow.h"
#include "QuickConnect.h"
#include "SessionPane.h"
#include "SshServer.h"
#include "SshWorker.h"
#include "TlsServer.h"
#include "VncCertificateDialog.h"
#include "Views.h"
#include <QCheckBox>
#include <QClipboard>
#include <QFileDialog>
#include <QInputDialog>
#include <QJsonArray>
#include <QJsonDocument>
#include <QLabel>
#include <QListWidget>
#include <QMessageBox>
#include <QMimeData>
#include <QPushButton>
#include <QSignalSpy>
#include <QTreeView>
#include <QUrl>

namespace {
const QString profileId = "e6683f1f-4e06-4200-9a17-89cd30c68b12";
QString fixtureDirectory() {
    const auto build = qEnvironmentVariable("RM_BUILD_DIR");
    if (build.isEmpty()) qFatal("Run file session tests through scripts/env.py.");
    return build + "/test-data/file-sessions-XXXXXX";
}
bool fixture(const QString& path, const QJsonObject& settings) {
    auto xml = ConnectionXml::create(); Secret master(QByteArray("mR3m"));
    const QJsonObject profile{{"id", profileId}, {"name", "Owned files"}, {"kind", "connection"}, {"parent", QJsonValue()}, {"overrides", settings}};
    const auto projection = QJsonDocument(QJsonObject{{"schema_version", 2}, {"profiles", QJsonArray{profile}}}).toJson(QJsonDocument::Compact);
    if (!xml || !xml->unlock(master) || !xml->patch(master, projection)) return false;
    const auto output = xml->serialize(master); QFile file(path);
    return output && file.open(QIODevice::WriteOnly) && file.write(*output) == output->size();
}
void write(const QString& path, const QByteArray& content) { QFile file(path); if (!file.open(QIODevice::WriteOnly) || file.write(content) != content.size()) qFatal("Cannot write a test file"); }
QByteArray read(const QString& path) { QFile file(path); return file.open(QIODevice::ReadOnly) ? file.readAll() : QByteArray("(missing)"); }

// Answers the browser's requests when the test says so.
struct FakeServer {
    using Action = RemoteFileRequest::Action; using State = RemoteFileEvent::State;
    explicit FakeServer(FileBrowser& browser) : browser(browser) {}
    void connect() { browser.setBackend({[this](const RemoteFileRequest& request) { requests << request; return quint64(requests.size()); }, [this](quint64 id) { canceled << id; }, [](const QString& name) { return name == "unusable" ? QString() : name; }}); }
    const RemoteFileRequest& last() const { return requests.last(); }
    void answer(State state, RemoteFileEvent event = {}, qsizetype id = 0) { event.state = state; event.id = quint64(id ? id : requests.size()); browser.fileEvent(event); }
    void list(const QString& path, const QList<RemoteFile>& files, qsizetype id = 0) { RemoteFileEvent event; event.path = path; event.entries = files; answer(State::Listed, event, id); }
    void fail(const QString& text, qsizetype id = 0) { RemoteFileEvent event; event.text = text; answer(State::Failed, event, id); }
    FileBrowser& browser; QList<RemoteFileRequest> requests; QList<quint64> canceled;
};
RemoteFile folder(const QString& name) { RemoteFile file; file.name = name; file.folder = true; file.mode = 0755; return file; }
RemoteFile file(const QString& name, quint64 size, qint64 modified = 0) { RemoteFile file; file.name = name; file.size = size; file.modified = modified; file.mode = 0644; return file; }
QTreeView* view(QWidget& browser) { return browser.findChild<QTreeView*>("filesView"); }
QStringList names(QWidget& browser) { QStringList names; auto* model = view(browser)->model(); for (int row = 0; row < model->rowCount(); ++row) names << model->index(row, 0).data().toString(); return names; }
void select(QWidget& browser, const QStringList& wanted) {
    auto* files = view(browser); files->clearSelection();
    for (int row = 0; row < files->model()->rowCount(); ++row) if (const auto index = files->model()->index(row, 0); wanted.contains(index.data(Qt::EditRole).toString())) files->selectionModel()->setCurrentIndex(index, QItemSelectionModel::Select | QItemSelectionModel::Rows);
}
QStringList selection(QWidget& browser) { QStringList names; for (const auto& index : view(browser)->selectionModel()->selectedRows()) names << index.data(Qt::EditRole).toString(); names.sort(); return names; }
QString message(QWidget& browser) { auto* label = browser.findChild<QLabel*>("filesMessage"); return label->isHidden() ? QString() : label->text(); }
QAction* action(QWidget& browser, const char* name) { return browser.findChild<QAction*>(name); }
QStringList transfers(QWidget& browser) { auto* list = browser.findChild<QTreeWidget*>("filesTransfers"); QStringList rows; for (int i = 0; i < list->topLevelItemCount(); ++i) rows << list->topLevelItem(i)->text(0) + ": " + list->topLevelItem(i)->text(2); return rows; }
void press(QWidget& browser, const char* button) { auto* found = browser.findChild<QPushButton*>(button); if (!found) qFatal("No button %s", button); found->click(); QCoreApplication::sendPostedEvents(nullptr, QEvent::DeferredDelete); }
QString status(SessionPane* pane) { return pane ? pane->findChild<QLabel*>("sessionStatus")->text() : QString(); }

// An FTP server without encryption that keeps its files in memory. The core's own tests cover
// the protocol; this one shows that the application uses it.
class PlainFtp final : public QObject {
public:
    PlainFtp() {
        server_.listen(QHostAddress::LocalHost); data_.listen(QHostAddress::LocalHost);
        connect(&data_, &QTcpServer::newConnection, this, [this] { run(); });
        connect(&server_, &QTcpServer::newConnection, this, [this] {
            auto* socket = server_.nextPendingConnection(); socket->write("220 Ready\r\n");
            connect(socket, &QTcpSocket::readyRead, this, [this, socket] { while (socket->canReadLine()) command(socket, socket->readLine().trimmed()); });
        });
    }
    quint16 port() const { return server_.serverPort(); }
    QMap<QByteArray, QByteArray> files; QList<QByteArray> commands;
private:
    void command(QTcpSocket* socket, const QByteArray& line) {
        commands << line; const auto word = line.split(' ').first(), value = line.mid(word.size() + 1), name = value.mid(value.lastIndexOf('/') + 1);
        const auto say = [socket](const QByteArray& text) { socket->write(text + "\r\n"); };
        if (word == "USER") say("331 Password"); else if (word == "PASS") say(value == "owned-password" ? "230 Welcome" : "530 Login incorrect");
        else if (word == "PWD") say("257 \"/\""); else if (word == "EPSV") say("229 Extended (|||" + QByteArray::number(data_.serverPort()) + "|)");
        else if (word == "LIST" || word == "RETR" || word == "STOR") { waiting_ = {socket, word, name}; say("150 Go"); run(); }
        else if (word == "DELE") say(files.remove(name) ? "250 Gone" : "550 No such file"); else if (word == "FEAT") say("500 Unknown"); else say("200 Fine");
    }
    void run() {
        if (!waiting_.socket || !data_.hasPendingConnections()) return;
        const auto job = std::exchange(waiting_, {}); auto* data = data_.nextPendingConnection();
        if (job.word == "STOR") {
            files[job.name].clear(); connect(data, &QTcpSocket::readyRead, this, [this, data, name = job.name] { files[name] += data->readAll(); });
            connect(data, &QTcpSocket::disconnected, this, [this, data, job] { files[job.name] += data->readAll(); if (job.socket) job.socket->write("226 Done\r\n"); data->deleteLater(); }); return;
        }
        QByteArray content = files.value(job.name);
        if (job.word == "LIST") { content.clear(); for (auto it = files.cbegin(); it != files.cend(); ++it) content += "-rw-r--r--   1 owner    group    " + QByteArray::number(it->size()).rightJustified(12) + " Jan 02  2026 " + it.key() + "\r\n"; }
        connect(data, &QTcpSocket::disconnected, this, [data, job] { if (job.socket) job.socket->write("226 Done\r\n"); data->deleteLater(); }); data->write(content); data->disconnectFromHost();
    }
    struct Job { QPointer<QTcpSocket> socket; QByteArray word, name; } waiting_;
    QTcpServer server_, data_;
};
}

class FileSessionsTest final : public QObject {
    Q_OBJECT
private slots:
    void browsesFoldersAndIgnoresLateAnswers() {
        FileBrowser browser; FakeServer server(browser); browser.resize(700, 400); browser.show(); QVERIFY(!view(browser)->isEnabled());
        server.connect(); QCOMPARE(server.last().path, QString()); QCOMPARE(int(server.last().action), int(FakeServer::Action::List));
        server.list("/home/me", {file("b.txt", 20, 100), folder("Zeta"), file("A.txt", 300, 50), folder("alpha")});
        QCOMPARE(browser.path(), QString("/home/me")); QCOMPARE(names(browser), QStringList({"alpha", "Zeta", "A.txt", "b.txt"}));
        // Folders stay on top, whatever the order.
        view(browser)->sortByColumn(1, Qt::DescendingOrder); QCOMPARE(names(browser), QStringList({"alpha", "Zeta", "A.txt", "b.txt"})); view(browser)->sortByColumn(2, Qt::AscendingOrder); QCOMPARE(names(browser).mid(2), QStringList({"A.txt", "b.txt"}));
        view(browser)->sortByColumn(0, Qt::DescendingOrder); QCOMPARE(names(browser), QStringList({"Zeta", "alpha", "b.txt", "A.txt"})); view(browser)->sortByColumn(0, Qt::AscendingOrder);
        select(browser, {"alpha"}); view(browser)->setFocus(); QTest::keyClick(view(browser), Qt::Key_Return); if (server.requests.size() == 1) action(browser, "filesOpen")->trigger();
        QCOMPARE(server.last().path, QString("/home/me/alpha")); const auto slow = server.requests.size();
        browser.open("/srv"); server.list("/srv", {file("x", 1)}); server.list("/home/me/alpha", {file("late", 1)}, slow); QCOMPARE(browser.path(), QString("/srv")); QCOMPARE(names(browser), QStringList("x"));
        // Going up selects the folder that was open. A refused folder leaves everything as it was.
        action(browser, "filesUp")->trigger(); QCOMPARE(server.last().path, QString("/")); server.list("/", {folder("etc"), folder("srv")}); QCOMPARE(selection(browser), QStringList("srv")); QVERIFY(!action(browser, "filesUp")->isEnabled());
        browser.open("/root"); server.fail("/root: Permission denied"); QCOMPARE(browser.path(), QString("/")); QCOMPARE(names(browser), QStringList({"etc", "srv"})); QCOMPARE(message(browser), QString("/root: Permission denied"));
        QCOMPARE(browser.findChild<QLineEdit*>("filesPath")->text(), QString("/")); action(browser, "filesHome")->trigger(); QCOMPARE(server.last().path, QString("/home/me"));
        // Characters that could disguise a name are shown as what they are: not part of it.
        server.list("/home/me", {file(QString::fromUtf8("a\xE2\x80\xAEtxt.exe"), 1), file("line\nbreak", 1)}); for (const auto& name : names(browser)) QVERIFY(name.contains(QChar(0xfffd)));
    }
    void changesAreAskedForAndShown() {
        FileBrowser browser; FakeServer server(browser); browser.setNativeDialogs(false); browser.show(); server.connect(); server.list("/data", {folder("old"), file("a", 1), file("b", 2)});
        using Action = FakeServer::Action; using State = FakeServer::State;
        action(browser, "filesNewFolder")->trigger(); auto* input = browser.findChild<QInputDialog*>("filesNewFolderDialog"); QVERIFY(input); input->setTextValue("new"); input->accept();
        QCOMPARE(int(server.last().action), int(Action::MakeFolder)); QCOMPARE(server.last().path, QString("/data/new")); server.answer(State::Done);
        // The list is read again, once, with the new folder selected.
        QTRY_COMPARE(int(server.last().action), int(Action::List)); server.list("/data", {folder("new"), folder("old"), file("a", 1), file("b", 2)}); QCOMPARE(view(browser)->currentIndex().data().toString(), QString("new"));
        select(browser, {"a"}); action(browser, "filesRename")->trigger(); auto* edit = view(browser)->findChild<QLineEdit*>(); QVERIFY(edit); QCOMPARE(edit->text(), QString("a")); edit->setText("c"); QTest::keyClick(edit, Qt::Key_Return);
        QTRY_COMPARE(int(server.last().action), int(Action::Rename)); QCOMPARE(server.last().path + ">" + server.last().target, QString("/data/a>/data/c")); QCOMPARE(names(browser).at(2), QString("a"));
        server.fail("/data/c already exists."); QCOMPARE(message(browser), QString("/data/c already exists.")); QTRY_COMPARE(int(server.last().action), int(Action::List)); server.list("/data", {folder("old"), file("a", 1), file("b", 2)});
        QCOMPARE(message(browser), QString("/data/c already exists.")); // the new listing does not hide the reason
        for (const QString name : {"", ".", "..", "x/y"}) { const auto count = server.requests.size(); view(browser)->model()->setData(view(browser)->model()->index(1, 0), name); QCOMPARE(server.requests.size(), count); }
        // Nothing is deleted without a clear yes.
        select(browser, {"old", "b"}); const auto before = server.requests.size(); action(browser, "filesDelete")->trigger(); auto* question = browser.findChild<QMessageBox*>("filesDeleteDialog"); QVERIFY(question);
        QVERIFY(question->text().contains("2 items") && question->text().contains("old") && question->informativeText().contains("everything in them")); QCOMPARE(question->defaultButton(), question->button(QMessageBox::Cancel)); question->reject(); QCoreApplication::sendPostedEvents(nullptr, QEvent::DeferredDelete);
        QCOMPARE(server.requests.size(), before); action(browser, "filesDelete")->trigger(); press(browser, "filesDeleteConfirm"); QCOMPARE(server.requests.size(), before + 2);
        QCOMPARE(server.requests.at(before).path, QString("/data/old")); QVERIFY(server.requests.at(before).folder); QCOMPARE(server.last().path, QString("/data/b")); QVERIFY(!server.last().folder); server.answer(State::Done, {}, before + 1); server.answer(State::Done, {}, before + 2);
        QTRY_COMPARE(int(server.last().action), int(Action::List)); QCOMPARE(server.requests.size(), before + 3); server.list("/data", {file("a", 1)});
        select(browser, {"a"}); action(browser, "filesPermissions")->trigger(); auto* dialog = browser.findChild<QDialog*>("filesModeDialog"); QVERIFY(dialog); auto* mode = dialog->findChild<QLineEdit*>("filesMode"); QCOMPARE(mode->text(), QString("644"));
        for (auto* box : dialog->findChildren<QCheckBox*>()) if (box->accessibleName() == "Group write") box->click(); QCOMPARE(mode->text(), QString("664")); dialog->accept(); QCOMPARE(int(server.last().action), int(Action::SetMode)); QCOMPARE(server.last().mode, 0664u);
        // Opening a folder just as a change is done: the new listing of this one must not take its place.
        browser.open("/data/deep"); const auto opening = server.requests.size(); server.answer(State::Done, {}, opening - 1); QTest::qWait(600); QCOMPARE(server.requests.size(), opening);
        server.list("/data/deep", {file("found", 1)}); QCOMPARE(browser.path(), QString("/data/deep")); QTRY_COMPARE(server.requests.size(), opening + 1); server.list("/data/deep", {file("found", 1)}); browser.open("/data"); server.list("/data", {file("a", 1)}); select(browser, {"a"});
        action(browser, "filesCopyPath")->trigger(); QCOMPARE(QGuiApplication::clipboard()->text(), QString("/data/a"));
    }
    void nothingIsReplacedWithoutAsking() {
        QTemporaryDir directory(fixtureDirectory()); QVERIFY(directory.isValid()); const auto local = [&](const QString& name) { return directory.filePath(name); }; write(local("a"), "1"); write(local("n"), "2");
        FileBrowser browser; FakeServer server(browser); browser.show(); server.connect(); server.list("/data", {folder("sub"), file("a", 1), file("z", 5, 77), file("unusable", 1)}); using Action = FakeServer::Action; using State = FakeServer::State;
        auto count = server.requests.size(); browser.upload({local("a"), local("n")}); auto* question = browser.findChild<QMessageBox*>("filesReplaceDialog"); QVERIFY(question); QVERIFY(question->text().contains("\"a\" is already on the server")); QCOMPARE(server.requests.size(), count);
        press(browser, "filesSkip"); QCOMPARE(server.requests.size(), count + 1); QCOMPARE(int(server.last().action), int(Action::Upload)); QCOMPARE(server.last().path, local("n")); QCOMPARE(server.last().target, QString("/data/n"));
        browser.upload({local("a")}); QVERIFY(!browser.findChild<QPushButton*>("filesSkip")); press(browser, "filesReplace"); QCOMPARE(server.last().target, QString("/data/a")); QCOMPARE(transfers(browser), QStringList({"n: Waiting", "a: Waiting"}));
        // Dropped on a folder: what it holds is not known, so this asks too.
        auto* model = view(browser)->model(); QMimeData dropped; dropped.setUrls({QUrl::fromLocalFile(local("n"))}); count = server.requests.size(); QVERIFY(model->canDropMimeData(&dropped, Qt::CopyAction, -1, -1, model->index(0, 0)));
        model->dropMimeData(&dropped, Qt::CopyAction, -1, -1, model->index(0, 0)); QTRY_VERIFY(browser.findChild<QMessageBox*>("filesReplaceDialog")); QCOMPARE(server.requests.size(), count); press(browser, "filesReplace"); QCOMPARE(server.last().target, QString("/data/sub/n"));
        // Downloads: only the files that the user agreed to may replace something.
        select(browser, {"a", "z", "sub"}); browser.download({folder("sub"), file("a", 1), file("z", 5, 77), file("unusable", 1)}, directory.path()); QVERIFY(message(browser).contains("unusable")); count = server.requests.size();
        press(browser, "filesReplace"); QCOMPARE(server.requests.size(), count + 3); const auto &one = server.requests.at(count), &two = server.requests.at(count + 1), &three = server.requests.at(count + 2);
        QVERIFY(one.folder && !one.replace); QCOMPARE(two.target, local("a")); QVERIFY(two.replace); QCOMPARE(three.target, local("z")); QVERIFY(!three.replace); QCOMPARE(three.size, quint64(5)); QCOMPARE(three.modified, qint64(77));
        // Progress, a partial success, a failure and a cancel.
        RemoteFileEvent event; event.done = 1024; event.total = 4096; event.path = "/data/z"; server.answer(State::Progress, event); QVERIFY(transfers(browser).last().contains("25%")); event.text = "1 item was not downloaded"; server.answer(State::Done, event); QVERIFY(transfers(browser).last().contains("1 item was not downloaded"));
        QSignalSpy failures(&browser, &FileBrowser::failed); server.fail("/data/a: Permission denied", count + 2); QCOMPARE(failures.size(), 1); QVERIFY(failures.first().first().toString().contains("could not be downloaded"));
        action(browser, "filesCancel")->trigger(); QCOMPARE(server.canceled.size(), 4); QVERIFY(std::is_sorted(server.canceled.rbegin(), server.canceled.rend())); server.answer(State::Canceled, {}, count + 1); QVERIFY(transfers(browser).at(3).endsWith("Canceled"));
        action(browser, "filesClear")->trigger(); QCOMPARE(transfers(browser), QStringList({"n: Waiting", "a: Waiting", "n: Waiting"}));
        // Losing the connection ends what was running, and says so.
        browser.setBackend({}); for (const auto& row : transfers(browser)) QVERIFY(row.endsWith("The connection ended")); QVERIFY(!view(browser)->isEnabled()); count = server.requests.size(); browser.refresh(); browser.upload({local("n")}); QCOMPARE(server.requests.size(), count);
    }
    void addressesChooseTheEncryption_data() {
        QTest::addColumn<QString>("text"); QTest::addColumn<QString>("host"); QTest::addColumn<int>("port"); QTest::addColumn<QString>("security");
        QTest::newRow("plain name") << "files.example.com" << "files.example.com" << 21 << "explicit"; QTest::newRow("port") << "host:2121" << "host" << 2121 << "explicit"; QTest::newRow("implicit port") << "host:990" << "host" << 990 << "implicit";
        QTest::newRow("ftp") << "ftp://host" << "host" << 21 << "none"; QTest::newRow("ftp port") << "FTP://host:2121/" << "host" << 2121 << "none"; QTest::newRow("ftps") << "ftps://host" << "host" << 990 << "implicit"; QTest::newRow("ftps port") << "ftps://[::1]:9900" << "::1" << 9900 << "implicit"; QTest::newRow("ftps v6") << "ftps://[::1]" << "::1" << 990 << "implicit";
    }
    void addressesChooseTheEncryption() {
        QFETCH(QString, text); QFETCH(QString, host); QFETCH(int, port); QFETCH(QString, security);
        const auto target = parseFtpTarget(text); QVERIFY(target); QCOMPARE(target->host, host); QCOMPARE(int(target->port), port); QCOMPARE(target->ftpSecurity, security); QCOMPARE(target->protocol, QString("ftp"));
        for (const auto* bad : {"ftp://", "ftp://a/b", "ftp://user@host", "http://host"}) QVERIFY(!parseFtpTarget(bad));
        QCOMPARE(followDefaultPort("host:990", "ftp", "sftp"), QString("host:22")); QCOMPARE(followDefaultPort("host:22", "sftp", "ftp"), QString("host:21"));
    }
    void settingsFollowTheProtocol() {
        QTemporaryDir directory(fixtureDirectory()); QVERIFY(directory.isValid()); const auto path = directory.filePath("connections.xml"); QVERIFY(fixture(path, {{"protocol", "ssh"}, {"host", "localhost"}, {"port", 22}, {"username", "someone"}}));
        MainWindow window(path, true); window.show(); QTRY_VERIFY(window.selectConnectionProfile({window.connectionFiles().first(), profileId}));
        const auto shown = [&](const char* key) { return !gridRow(window, key)->isHidden(); };
        setGridChoice(window, "protocol", "sftp"); QVERIFY(waitGridSaved(window)); QCOMPARE(gridValue(window, "port").toInt(), 22); QVERIFY(shown("username") && shown("password") && shown("ssh_auth") && shown("ssh_tunnel") && shown("port") && !shown("ftp_security") && !shown("domain"));
        QVERIFY(read(path).contains("Protocol=\"SSH2\"")); QVERIFY(read(path).contains("RmProtocol=\"SFTP\""));
        setGridChoice(window, "protocol", "ftp"); QVERIFY(waitGridSaved(window)); QCOMPARE(gridValue(window, "port").toInt(), 21); QVERIFY(shown("username") && shown("password") && !shown("ssh_auth") && shown("ssh_tunnel") && shown("ftp_security") && !shown("domain")); QCOMPARE(gridValue(window, "ftp_security").toString(), QString("explicit"));
        setGridChoice(window, "ftp_security", "implicit"); QVERIFY(waitGridSaved(window)); QCOMPARE(gridValue(window, "port").toInt(), 990); setGridChoice(window, "ftp_security", "none"); QVERIFY(waitGridSaved(window)); QCOMPARE(gridValue(window, "port").toInt(), 21);
        QVERIFY(read(path).contains("Protocol=\"RAW\"")); QVERIFY(read(path).contains("RmProtocol=\"FTP\"")); QVERIFY(read(path).contains("RmFtpSecurity=\"none\""));
        setGridChoice(window, "protocol", "ssh"); QVERIFY(waitGridSaved(window)); QCOMPARE(gridValue(window, "port").toInt(), 22); QVERIFY(!read(path).contains("RmProtocol")); QVERIFY(!shown("ftp_security"));
    }
    void serverKeysAreAskedAbout_data() { QTest::addColumn<QString>("protocol"); QTest::newRow("sftp") << "sftp"; QTest::newRow("ssh") << "ssh"; }
    void serverKeysAreAskedAbout() {
        QFETCH(QString, protocol); SshServer ssh(fixtureDirectory()); if (!ssh.start()) QSKIP("Needs OpenSSH's sshd");
        QTemporaryDir directory(fixtureDirectory()); QVERIFY(directory.isValid()); const auto path = directory.filePath("connections.xml"), keys = directory.filePath("ssh-host-keys.json");
        auto settings = ssh.settings(); settings["protocol"] = protocol; QVERIFY(fixture(path, settings));
        MainWindow window(path, true, nullptr, {}, keys); window.show(); QTRY_VERIFY(window.selectConnectionProfile({window.connectionFiles().first(), profileId})); window.connectSelected();
        const auto question = [&] { return window.findChild<SshHostKeyDialog*>(); }; const auto pane = [&] { return window.findChild<SessionPane*>(); };
        const auto answer = [&](const char* button) { question()->findChild<QPushButton*>(button)->click(); QCoreApplication::sendPostedEvents(nullptr, QEvent::DeferredDelete); };
        const auto connected = (protocol == "ssh" ? "SSH" : "SFTP") + QString(" — connected");
        // The user's key is not offered while the server's is in question, nor after it is refused.
        QTRY_VERIFY_WITH_TIMEOUT(question(), 15000); QVERIFY(question()->text().contains(QString("127.0.0.1:%1").arg(ssh.port))); QVERIFY(status(pane()).contains("verify server key"));
        QTest::qWait(200); QVERIFY(!ssh.sawSignIn()); answer("sshTrustCancel"); QTRY_COMPARE(status(pane()), QString("The SSH server key was not approved.")); QVERIFY(!ssh.sawSignIn());
        window.reconnectCurrent(); QTRY_VERIFY_WITH_TIMEOUT(question(), 15000); answer("sshTrustOnce"); QTRY_COMPARE_WITH_TIMEOUT(status(pane()), connected, 15000); QVERIFY(!QFile::exists(keys));
        window.reconnectCurrent(); QTRY_VERIFY_WITH_TIMEOUT(question(), 15000); answer("sshTrustSave"); QTRY_COMPARE_WITH_TIMEOUT(status(pane()), connected, 15000); QVERIFY(QFile::exists(keys));
        QPointer<SessionPane> before = pane(); window.reconnectCurrent(); QTRY_VERIFY(!before || pane() != before); QTRY_COMPARE_WITH_TIMEOUT(status(pane()), connected, 15000); QVERIFY(!question());
        // Another key was trusted before.
        { SshHostKeyStore store(keys); const auto seen = store.inspect(makeSshHostKey("127.0.0.1", ssh.port, ssh.publicKey("user"))); QVERIFY(store.decide(seen.inspection->ticket, SshHostKeyDecision::ReplaceAndConnect).allowed); }
        window.reconnectCurrent(); QTRY_VERIFY_WITH_TIMEOUT(question(), 15000); QVERIFY(question()->text().contains("has changed"));
        // Closing the tab closes the question, and that saves nothing.
        const auto saved = read(keys); window.closeTab(0); QTRY_VERIFY(!question()); QTRY_COMPARE_WITH_TIMEOUT(SshWorker::activeWorkers(), 0, 5000); QCOMPARE(read(keys), saved);
    }
    void sftpWorksOnTheSystemsServer() {
        SshServer ssh(fixtureDirectory()); if (!ssh.start()) QSKIP("Needs OpenSSH's sshd");
        QTemporaryDir directory(fixtureDirectory()); QVERIFY(directory.isValid()); const auto root = QFileInfo(directory.path()).canonicalFilePath(), path = root + "/connections.xml"; QVERIFY(QDir(root).mkpath("server/inner") && QDir(root).mkpath("back")); write(root + "/server/hello.txt", "hello"); write(root + "/server/inner/deep", "deep"); write(root + "/up.bin", QByteArray(3000000, 'u'));
        auto settings = ssh.settings(); settings["protocol"] = "sftp"; QVERIFY(fixture(path, settings)); KeyAnswers answers;
        MainWindow window(path, true, nullptr, {}, root + "/ssh-host-keys.json"); window.resize(1000, 700); window.show(); QTRY_VERIFY(window.selectConnectionProfile({window.connectionFiles().first(), profileId})); window.connectSelected();
        QTRY_VERIFY(window.findChild<SessionPane*>()); auto* pane = window.findChild<SessionPane*>(); auto* browser = pane->findChild<FileBrowser*>(); QVERIFY(browser); QVERIFY(!pane->findChild<TerminalView*>());
        QTRY_VERIFY2_WITH_TIMEOUT(!browser->path().isEmpty(), qPrintable(status(pane) + ssh.log), 15000); QCOMPARE(browser->path(), QFileInfo(QDir::homePath()).canonicalFilePath());
        browser->open(root + "/server"); QTRY_COMPARE(names(*browser), QStringList({"inner", "hello.txt"}));
        browser->upload({root + "/up.bin"}); QTRY_COMPARE(names(*browser), QStringList({"inner", "hello.txt", "up.bin"})); QCOMPARE(read(root + "/server/up.bin"), read(root + "/up.bin")); QVERIFY(transfers(*browser).first().contains("Finished"));
        browser->download({folder("inner"), file("hello.txt", 5)}, root + "/back"); QTRY_COMPARE(read(root + "/back/hello.txt"), QByteArray("hello")); QCOMPARE(read(root + "/back/inner/deep"), QByteArray("deep"));
        if (const auto shot = qEnvironmentVariable("RM_FILES_SHOT"); !shot.isEmpty()) QVERIFY(window.grab().save(shot));
        select(*browser, {"hello.txt"}); view(*browser)->model()->setData(view(*browser)->currentIndex(), "renamed"); QTRY_VERIFY(QFile::exists(root + "/server/renamed")); QTRY_VERIFY(names(*browser).contains("renamed"));
        select(*browser, {"inner", "up.bin"}); action(*browser, "filesDelete")->trigger(); press(*browser, "filesDeleteConfirm"); QTRY_COMPARE(QDir(root + "/server").entryList(QDir::AllEntries | QDir::NoDotAndDotDot), QStringList("renamed")); QTRY_COMPARE(names(*browser), QStringList("renamed"));
        // The server goes away.
        ssh.kill(); QTRY_VERIFY_WITH_TIMEOUT(!view(*browser)->isEnabled(), 10000); QVERIFY(pane->disconnected()); QCOMPARE(names(*browser), QStringList("renamed"));
        window.closeTab(0); QTRY_COMPARE_WITH_TIMEOUT(SshWorker::activeWorkers(), 0, 5000);
    }
    void ftpWithoutEncryptionSaysSo() {
        PlainFtp server; server.files["read me.txt"] = "content"; QTemporaryDir directory(fixtureDirectory()); QVERIFY(directory.isValid()); write(directory.filePath("up"), "sent");
        MainWindow window(directory.filePath("connections.xml"), true); window.show(); QTRY_COMPARE(window.documentState(), MainWindow::DocumentState::Open);
        window.setQuickConnectProtocol("ftp"); window.quickConnect(QString("ftp://localhost:%1").arg(server.port())); auto* dialog = window.findChild<QDialog*>("CredentialsDialog"); QVERIFY(dialog); QCOMPARE(dialog->windowTitle(), QString("FTP session credentials")); QVERIFY(dialog->findChild<QLineEdit*>("domainEdit")->isHidden());
        dialog->findChild<QLineEdit*>("usernameEdit")->setText("someone"); dialog->findChild<QLineEdit*>("passwordEdit")->setText("owned-password"); dialog->accept(); QTRY_VERIFY(window.findChild<SessionPane*>()); auto* pane = window.findChild<SessionPane*>(); auto* browser = pane->findChild<FileBrowser*>(); QVERIFY(browser);
        QTRY_VERIFY2_WITH_TIMEOUT(names(*browser) == QStringList("read me.txt"), qPrintable(status(pane) + names(*browser).join(',')), 15000); QVERIFY(status(pane).contains("UNENCRYPTED"));
        auto* notices = window.findChild<QListWidget*>("notificationsList"); bool warned = false; for (int i = 0; i < notices->count(); ++i) warned = warned || notices->item(i)->data(Qt::UserRole + 1).toString().contains("your password and the files"); QVERIFY(warned);
        browser->upload({directory.filePath("up")}); QTRY_COMPARE(server.files.value("up"), QByteArray("sent")); QTRY_VERIFY(names(*browser).contains("up")); browser->download({file("read me.txt", 7)}, directory.path()); QTRY_COMPARE(read(directory.filePath("read me.txt")), QByteArray("content"));
        window.closeTab(0); QTRY_COMPARE_WITH_TIMEOUT(SshWorker::activeWorkers(), 0, 5000);
    }
    void ftpCertificateIsReviewedBeforeSignIn() {
        TlsServer server("530 Login incorrect\r\n", "220 Ready\r\n"); QTemporaryDir directory(fixtureDirectory()); QVERIFY(directory.isValid()); const auto root = QFileInfo(directory.path()).canonicalFilePath(), path = root + "/connections.xml";
        QVERIFY(fixture(path, {{"protocol", "ftp"}, {"host", "localhost"}, {"port", server.port()}, {"username", "someone"}, {"ftp_security", "implicit"}}));
        MainWindow window(path, true, nullptr, {}, {}, {}, root + "/preferences.json"); window.show(); QTRY_VERIFY(window.selectConnectionProfile({window.connectionFiles().first(), profileId})); window.connectSelected();
        const auto signIn = [&] { QTRY_VERIFY(window.findChild<QDialog*>("CredentialsDialog")); auto* dialog = window.findChild<QDialog*>("CredentialsDialog"); dialog->findChild<QLineEdit*>("passwordEdit")->setText("owned-password"); dialog->accept(); QCoreApplication::sendPostedEvents(nullptr, QEvent::DeferredDelete); QTRY_VERIFY_WITH_TIMEOUT(window.findChild<VncCertificateDialog*>(), 15000); };
        signIn(); QVERIFY(status(window.findChild<SessionPane*>()).contains("FTP — review the server certificate")); QVERIFY(server.received.isEmpty());
        press(window, "vncTrustCancel"); QTRY_COMPARE(status(window.findChild<SessionPane*>()), QString("The server certificate was not trusted.")); QVERIFY(server.received.isEmpty());
        window.reconnectCurrent(); signIn(); press(window, "vncTrustOnce"); QTRY_VERIFY(status(window.findChild<SessionPane*>()).contains("did not accept the user name and password")); QVERIFY(server.received.startsWith("USER someone\r\n"));
    }
};
QTEST_MAIN(FileSessionsTest)
#include "file_sessions.moc"
