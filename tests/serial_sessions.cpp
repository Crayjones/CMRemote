#include "MainWindow.h"
#include "ClipboardDriver.h"
#include "ConnectionXml.h"
#include "GridDriver.h"
#include "ProfileEditor.h"
#include "SessionPane.h"
#include "SshWorker.h"
#include "TerminalScreen.h"
#include "Views.h"
#include <QAction>
#include <QDialog>
#include <QDir>
#include <QFile>
#include <QJsonArray>
#include <QJsonDocument>
#include <QLabel>
#include <QListWidget>
#include <QMenu>
#include <QTemporaryDir>
#include <QTest>
#include <QToolButton>
#include <fcntl.h>
#include <sys/ioctl.h>
#include <termios.h>
#include <unistd.h>
#ifdef Q_OS_MACOS
#include <util.h>
#else
#include <pty.h>
#endif

namespace {
const QString profileId = "e6683f1f-4e06-4200-9a17-89cd30c68b12";
QString fixtureDirectory() {
    const auto build = qEnvironmentVariable("RM_BUILD_DIR");
    if (build.isEmpty()) qFatal("Run serial session tests through scripts/env.py.");
    return build + "/test-data/serial-sessions-XXXXXX";
}
bool fixture(const QString& path, const QJsonObject& settings) {
    auto xml = ConnectionXml::create(); Secret master(QByteArray("mR3m"));
    const QJsonObject profile{{"id", profileId}, {"name", "Owned switch"}, {"kind", "connection"}, {"parent", QJsonValue()}, {"overrides", settings}};
    const auto projection = QJsonDocument(QJsonObject{{"schema_version", 2}, {"profiles", QJsonArray{profile}}}).toJson(QJsonDocument::Compact);
    if (!xml || !xml->unlock(master) || !xml->patch(master, projection)) return false;
    const auto output = xml->serialize(master); QFile file(path);
    return output && file.open(QIODevice::WriteOnly) && file.write(*output) == output->size();
}
// A pseudo-terminal pair: the app opens one end by name, and the test is the device on the other.
class Device {
public:
    Device() { char name[256]; if (openpty(&device_, &line_, name, nullptr, nullptr) != 0) qFatal("No pseudo-terminal"); port = QString::fromLocal8Bit(name); fcntl(device_, F_SETFL, O_NONBLOCK); }
    ~Device() { unplug(); ::close(line_); }
    void unplug() { if (device_ >= 0) ::close(device_); device_ = -1; }
    void send(const QByteArray& bytes) { QCOMPARE(::write(device_, bytes.constData(), size_t(bytes.size())), ssize_t(bytes.size())); }
    QByteArray received() { char bytes[4096]; for (ssize_t length; (length = ::read(device_, bytes, sizeof bytes)) > 0;) received_.append(bytes, length); return received_; }
    // Bits per second, as the port has it.
    int speed() const {
#ifdef Q_OS_LINUX
        // The older call only says that the speed is not one of its constants. The header with
        // this structure cannot be used beside termios.h.
        struct { tcflag_t flags[4]; cc_t line, characters[19]; quint32 input, output; } settings{};
        return ioctl(line_, _IOR('T', 0x2A, decltype(settings)), &settings) == 0 ? int(settings.output) : -1;
#else
        termios settings; tcgetattr(line_, &settings); return int(cfgetospeed(&settings));
#endif
    }
    QString port;
private:
    int device_ = -1, line_ = -1; QByteArray received_;
};
QString status(SessionPane* pane) { return pane->findChild<QLabel*>("sessionStatus")->text(); }
bool shows(TerminalView* view, const QString& text) {
    auto* screen = view->screen();
    for (int i = 0; i < screen->historyLines() + screen->cells().height(); ++i) if (screen->lineText(i).contains(text)) return true;
    return false;
}
}

class SerialSessionsTest : public QObject {
    Q_OBJECT
private slots:
    void initTestCase() { QVERIFY(QDir().mkpath(qEnvironmentVariable("RM_BUILD_DIR") + "/test-data")); }
    void cleanup() { QTRY_COMPARE_WITH_TIMEOUT(SshWorker::activeWorkers(), 0, 5000); }
    void typedPorts() {
        struct Typed { const char *input, *port; int speed; };
        for (const auto& example : {Typed{" COM3 ", "COM3", 9600}, Typed{"COM12 115200", "COM12", 115200}, Typed{"/dev/cu.usbserial-0001", "/dev/cu.usbserial-0001", 9600}, Typed{"/dev/cu.My Adapter  57600", "/dev/cu.My Adapter", 57600}}) {
            const auto target = parseSerialTarget(example.input); QVERIFY(target); QCOMPARE(target->host, QString(example.port)); QCOMPARE(target->serialSpeed, example.speed);
            QCOMPARE(target->endpoint(), QString(example.port)); QVERIFY(*normalizeSessionTarget(sessionTarget(target->overrides())) == *target);
        }
        for (const auto* bad : {"", "  ", "COM3 0", "COM3 99999999"}) QVERIFY(!parseSerialTarget(bad));
    }
    void quickConnectOpensAPort() {
        QTemporaryDir directory(fixtureDirectory()); QVERIFY(directory.isValid()); Device device; auto host = std::make_shared<TestClipboardEndpoint>();
        MainWindow window(directory.filePath("connections.xml"), true, nullptr, host); window.resize(1000, 650); window.show(); QTRY_COMPARE(window.documentState(), MainWindow::DocumentState::Open);
        window.setQuickConnectProtocol("serial"); window.quickConnect(device.port + " 115200"); QVERIFY(!window.findChild<QDialog*>("CredentialsDialog"));
        auto* pane = window.findChild<SessionPane*>(); QVERIFY(pane); auto* view = pane->findChild<TerminalView*>(); QVERIFY(view);
        QTRY_COMPARE(status(pane), QString("Serial — connected")); QCOMPARE(device.speed(), 115200); QVERIFY(!pane->findChild<QLabel*>("sessionStatus")->isVisible());
        // The device echoes; nothing is shown twice, and a return is a single character.
        device.send("Switch> "); QTRY_VERIFY(shows(view, "Switch>")); QTest::keyClicks(view, "enable"); QTest::keyClick(view, Qt::Key_Return); QTRY_COMPARE(device.received(), QByteArray("enable\r")); QVERIFY(!shows(view, "enable"));
        host->text = "vlan 10\nexit\n"; QVERIFY(view->pasteClipboard()); QTRY_COMPARE(device.received(), QByteArray("enable\rvlan 10\rexit\r"));
        QVERIFY(pane->sendBreak()); QTest::keyClicks(view, "x"); QTRY_VERIFY(device.received().endsWith("x")); QCOMPARE(status(pane), QString("Serial — connected"));
        device.unplug(); QTRY_COMPARE(status(pane), device.port + " was disconnected."); QVERIFY(!pane->sendBreak());
    }
    void savedConnectionOpensAndReconnects() {
        QTemporaryDir directory(fixtureDirectory()); QVERIFY(directory.isValid()); Device device; const auto path = directory.filePath("connections.xml");
        // An SSH tunnel that the connection inherited or used before does not matter to a local port.
        QVERIFY(fixture(path, {{"protocol", "serial"}, {"host", device.port}, {"username", "private-account"}, {"serial_speed", 38400}, {"ssh_tunnel", "Missing"}}));
        MainWindow window(path, true); window.show(); QTRY_VERIFY(window.selectConnectionProfile({window.connectionFiles().first(), profileId}));
        window.connectSelected(); auto* pane = window.findChild<SessionPane*>(); QVERIFY(pane); QTRY_COMPARE(status(pane), QString("Serial — connected")); QCOMPARE(device.speed(), 38400); QVERIFY(pane->target().username.isEmpty());
        window.reconnectCurrent(); QTRY_VERIFY(window.findChild<SessionPane*>() && window.findChild<SessionPane*>() != pane); QTRY_COMPARE(status(window.findChild<SessionPane*>()), QString("Serial — connected"));
        window.closeTab(0); QTRY_COMPARE_WITH_TIMEOUT(SshWorker::activeWorkers(), 0, 5000);
        window.findChild<QAction*>("actionHostStatus")->trigger(); auto* messages = window.findChild<QListWidget*>("notificationsList"); QVERIFY(messages->item(messages->count() - 1)->text().contains("is a port of this computer"));
    }
    void configShowsOnlyWhatApplies() {
        QTemporaryDir directory(fixtureDirectory()); QVERIFY(directory.isValid()); const auto path = directory.filePath("connections.xml"); QVERIFY(fixture(path, {{"protocol", "rdp"}, {"host", "server"}, {"port", 3389}}));
        MainWindow window(path, true); window.show(); QTRY_VERIFY(window.selectConnectionProfile({window.connectionFiles().first(), profileId}));
        for (const auto* key : {"serial_speed", "serial_format", "serial_flow"}) QVERIFY2(gridRow(window, key)->isHidden(), key);
        QCOMPARE(gridRow(window, "host")->text(0), QString("Hostname/IP")); setGridChoice(window, "protocol", "serial"); QVERIFY(waitGridSaved(window));
        for (const auto* key : {"port", "username", "password", "domain", "ssh_tunnel", "resolution", "local_echo"}) QVERIFY2(gridRow(window, key)->isHidden(), key);
        for (const auto* key : {"host", "serial_speed", "serial_format", "serial_flow"}) QVERIFY2(!gridRow(window, key)->isHidden(), key);
        QCOMPARE(gridRow(window, "host")->text(0), QString("Serial port")); QCOMPARE(gridRow(window, "serial_speed")->text(1), QString("9600")); QCOMPARE(gridRow(window, "serial_format")->text(1), QString("8N1"));
        setGridText(window, "host", "/dev/cu.owned"); QVERIFY(waitGridSaved(window)); setGridChoice(window, "serial_speed", 115200); QVERIFY(waitGridSaved(window)); setGridChoice(window, "serial_flow", "software"); QVERIFY(waitGridSaved(window));
        QFile file(path); QVERIFY(file.open(QIODevice::ReadOnly)); const auto saved = file.readAll(); for (const auto* text : {"Protocol=\"RAW\"", "RmProtocol=\"Serial\"", "Hostname=\"/dev/cu.owned\"", "RmSerialSpeed=\"115200\"", "RmSerialFlow=\"software\""}) QVERIFY2(saved.contains(text), text);
        QVERIFY(!window.findChild<QAction*>("actionDifferentCredentials")->isEnabled());
        setGridChoice(window, "protocol", "ssh"); QVERIFY(waitGridSaved(window)); QCOMPARE(gridValue(window, "port").toInt(), 22); QCOMPARE(gridRow(window, "host")->text(0), QString("Hostname/IP"));
    }
    void failuresAreExplained() {
        QTemporaryDir directory(fixtureDirectory()); QVERIFY(directory.isValid()); MainWindow window(directory.filePath("connections.xml"), true); window.show(); QTRY_COMPARE(window.documentState(), MainWindow::DocumentState::Open);
        window.setQuickConnectProtocol("serial"); window.quickConnect("/dev/cmremote-missing"); QTRY_COMPARE(status(window.findChild<SessionPane*>()), QString("There is no serial port named /dev/cmremote-missing."));
    }
};
QTEST_MAIN(SerialSessionsTest)
#include "serial_sessions.moc"
