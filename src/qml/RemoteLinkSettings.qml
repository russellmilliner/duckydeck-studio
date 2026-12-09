import QtQuick
import QtQuick.Layouts
import QtQuick.Controls as QQC2
import org.kde.kirigami as Kirigami

ColumnLayout {
    id: remoteLinkRoot
    spacing: 12

    property var controller: null
    readonly property var deviceController: controller
    property real fontScale: (controller && controller.uiTextScale > 0
        ? controller.uiTextScale
        : 100) / 100.0
    property color highContrastPositiveText: "#4ade80"
    property color highContrastWarningText: "#fbbf24"

    property string linkMode: "off"
    property bool showRemoteSecret: false
    property string remoteFeedback: ""

    function syncRemoteLinkFieldsFromController() {
        remoteLinkRoot.linkMode = deviceController.remoteLinkMode || "off"
        remoteHostField.text = deviceController.remoteLinkHost || ""
        remoteRemotePortField.text = String(deviceController.remoteLinkPort || 52007)
        remoteLocalPortField.text = String(deviceController.remoteLinkPort || 52007)
        remoteListenAddressField.text = deviceController.remoteLinkListenAddress || "0.0.0.0"
        remoteViewerAppField.text = deviceController.remoteLinkViewerApps || ""
        remoteViewerTitleField.text = deviceController.remoteLinkViewerTitles || ""
        remoteViewerIdsField.text = deviceController.remoteLinkViewerIds || ""
        remoteRemoteIdField.text = deviceController.remoteLinkSenderId || ""
        remoteSecretField.text = deviceController.remoteLinkSecret || ""
    }

    // Section: Remote Link (link between two instances across a remote session)
    Rectangle {
        Kirigami.Theme.colorSet: Kirigami.Theme.View
        Kirigami.Theme.inherit: false
        Layout.fillWidth: true
        implicitHeight: remoteCol.implicitHeight + 20
        radius: 8
        color: Kirigami.Theme.alternateBackgroundColor
        border.color: deviceController.remoteLinkMode !== "off"
            ? Kirigami.Theme.positiveTextColor
            : Qt.alpha(Kirigami.Theme.textColor, Kirigami.Theme.frameContrast)
        border.width: 1

        ColumnLayout {
            id: remoteCol
            anchors.fill: parent
            anchors.margins: 10
            spacing: 8

            RowLayout {
                Layout.fillWidth: true
                spacing: 8

                QQC2.Label {
                    text: qsTr("🖥 REMOTE LINK (RDP / VNC / VM SESSIONS)")
                    font.bold: true
                    font.pointSize: 10 * remoteLinkRoot.fontScale
                    color: Kirigami.Theme.disabledTextColor
                    Layout.fillWidth: true
                    wrapMode: Text.WordWrap
                }

                Rectangle {
                    radius: 4
                    color: deviceController.remoteLinkMode !== "off"
                        ? Qt.alpha(Kirigami.Theme.positiveTextColor, 0.18)
                        : Qt.alpha(Kirigami.Theme.textColor, 0.1)
                    border.color: deviceController.remoteLinkMode !== "off"
                        ? Kirigami.Theme.positiveTextColor
                        : Qt.alpha(Kirigami.Theme.textColor, 0.3)
                    border.width: 1
                    implicitWidth: remoteStatusBadgeLbl.implicitWidth + 12
                    implicitHeight: 22

                    QQC2.Label {
                        id: remoteStatusBadgeLbl
                        anchors.centerIn: parent
                        text: deviceController.remoteLinkStatus || "off"
                        font.family: "monospace"
                        font.bold: true
                        font.pointSize: 10 * remoteLinkRoot.fontScale
                        color: deviceController.remoteLinkMode !== "off"
                            ? remoteLinkRoot.highContrastPositiveText
                            : Kirigami.Theme.disabledTextColor
                    }
                }
            }

            Rectangle {
                Layout.fillWidth: true
                radius: 6
                color: Qt.alpha("#f59e0b", 0.14)
                border.color: Qt.alpha("#f59e0b", 0.65)
                border.width: 1
                implicitHeight: remoteInfoCol.implicitHeight + 14

                ColumnLayout {
                    id: remoteInfoCol
                    anchors.fill: parent
                    anchors.margins: 7
                    spacing: 4

                    QQC2.Label {
                        text: qsTr("⚠ What This Does — Please Read Before Enabling")
                        font.bold: true
                        font.pointSize: 10 * remoteLinkRoot.fontScale
                        color: remoteLinkRoot.highContrastWarningText
                        Layout.fillWidth: true
                        wrapMode: Text.WordWrap
                    }

                    QQC2.Label {
                        text: qsTr("• Remote (inside the remote session — RDP, VNC, a VM console, etc.): this instance evaluates its own auto-switch rules and broadcasts the matched profile name over the network. It does not need a duckyPad and never switches one.
• Local (the duckyPad is connected to THIS computer): the received profile is applied only while the remote-session viewer (e.g. mstsc, a VNC viewer, or the VM display) is your active window; otherwise your own local rules apply as usual.
• Works over any connection that can reach the local instance's UDP port — forward it through NAT, gateways, or the hypervisor as needed. Both sides should keep the same auto-switch rules. Traffic is plain UDP: the optional shared secret only authenticates it, it is not encrypted, so use this on trusted networks only.
• Identity: every datagram carries the remote's configured Remote ID, and the local instance ignores any datagram whose ID is not on its list. Nothing is generated automatically — pick a short ID yourself, enter it in the remote instance, and enter the same value in the local instance's allowed-ID list.")
                        font.pointSize: 10 * remoteLinkRoot.fontScale
                        color: Kirigami.Theme.textColor
                        Layout.fillWidth: true
                        wrapMode: Text.WordWrap
                    }
                }
            }

            // Flow (not RowLayout): the three mode labels are long and radios cannot
            // shrink or wrap, so a row would force the card wider than the window.
            Flow {
                Layout.fillWidth: true
                spacing: 16

                QQC2.RadioButton {
                    id: linkModeOff
                    text: qsTr("Off")
                    font.pointSize: 10 * remoteLinkRoot.fontScale
                    checked: remoteLinkRoot.linkMode === "off"
                    onToggled: remoteLinkRoot.linkMode = "off"
                }

                QQC2.RadioButton {
                    id: linkModeRemote
                    text: qsTr("Remote: this app runs INSIDE the remote session (RDP / VNC / VM)")
                    font.pointSize: 10 * remoteLinkRoot.fontScale
                    checked: remoteLinkRoot.linkMode === "remote"
                    onToggled: remoteLinkRoot.linkMode = "remote"
                }

                QQC2.RadioButton {
                    id: linkModeLocal
                    text: qsTr("Local: the duckyPad is connected to THIS computer")
                    font.pointSize: 10 * remoteLinkRoot.fontScale
                    checked: remoteLinkRoot.linkMode === "local"
                    onToggled: remoteLinkRoot.linkMode = "local"
                }
            }

            // Remote settings
            ColumnLayout {
                visible: remoteLinkRoot.linkMode === "remote"
                Layout.fillWidth: true
                spacing: 6

                QQC2.Label {
                    text: qsTr("Remote settings:")
                    font.bold: true
                    font.pointSize: 10 * remoteLinkRoot.fontScale
                    color: Kirigami.Theme.disabledTextColor
                }

                Flow {
                    Layout.fillWidth: true
                    spacing: 8

                    QQC2.Label {
                        text: qsTr("Send to address:")
                        font.bold: true
                        font.pointSize: 10 * remoteLinkRoot.fontScale
                        height: 28
                        verticalAlignment: Text.AlignVCenter
                    }

                    QQC2.TextField {
                        id: remoteHostField
                        width: 170
                        font.family: "monospace"
                        font.pointSize: 10 * remoteLinkRoot.fontScale
                        selectByMouse: true
                        placeholderText: qsTr("IP or hostname of the local machine")
                    }

                    QQC2.Label {
                        text: qsTr("Port:")
                        font.bold: true
                        font.pointSize: 10 * remoteLinkRoot.fontScale
                        height: 28
                        verticalAlignment: Text.AlignVCenter
                    }

                    QQC2.TextField {
                        id: remoteRemotePortField
                        width: 80
                        font.family: "monospace"
                        font.pointSize: 10 * remoteLinkRoot.fontScale
                        selectByMouse: true
                        placeholderText: "52007"
                        validator: IntValidator { bottom: 1; top: 65535 }
                    }

                    QQC2.Label {
                        text: qsTr("Remote ID:")
                        font.bold: true
                        font.pointSize: 10 * remoteLinkRoot.fontScale
                        height: 28
                        verticalAlignment: Text.AlignVCenter
                    }

                    QQC2.TextField {
                        id: remoteRemoteIdField
                        width: 150
                        font.family: "monospace"
                        font.pointSize: 10 * remoteLinkRoot.fontScale
                        selectByMouse: true
                        placeholderText: qsTr("e.g. work-pc (≤32 chars)")
                    }
                }
            }

            // Local settings
            ColumnLayout {
                visible: remoteLinkRoot.linkMode === "local"
                Layout.fillWidth: true
                spacing: 6

                QQC2.Label {
                    text: qsTr("Local settings:")
                    font.bold: true
                    font.pointSize: 10 * remoteLinkRoot.fontScale
                    color: Kirigami.Theme.disabledTextColor
                }

                Flow {
                    Layout.fillWidth: true
                    spacing: 8

                    QQC2.Label {
                        text: qsTr("Receive address:")
                        font.bold: true
                        font.pointSize: 10 * remoteLinkRoot.fontScale
                        height: 28
                        verticalAlignment: Text.AlignVCenter
                    }

                    QQC2.TextField {
                        id: remoteListenAddressField
                        width: 120
                        font.family: "monospace"
                        font.pointSize: 10 * remoteLinkRoot.fontScale
                        selectByMouse: true
                        placeholderText: "0.0.0.0"
                    }

                    QQC2.Label {
                        text: qsTr("Port:")
                        font.bold: true
                        font.pointSize: 10 * remoteLinkRoot.fontScale
                        height: 28
                        verticalAlignment: Text.AlignVCenter
                    }

                    QQC2.TextField {
                        id: remoteLocalPortField
                        width: 80
                        font.family: "monospace"
                        font.pointSize: 10 * remoteLinkRoot.fontScale
                        selectByMouse: true
                        placeholderText: "52007"
                        validator: IntValidator { bottom: 1; top: 65535 }
                    }
                }

                Flow {
                    Layout.fillWidth: true
                    spacing: 8

                    QQC2.Label {
                        text: qsTr("Viewer app names (any of):")
                        font.bold: true
                        font.pointSize: 10 * remoteLinkRoot.fontScale
                        height: 28
                        verticalAlignment: Text.AlignVCenter
                    }

                    QQC2.TextField {
                        id: remoteViewerAppField
                        width: 170
                        font.family: "monospace"
                        font.pointSize: 10 * remoteLinkRoot.fontScale
                        selectByMouse: true
                        placeholderText: qsTr("e.g. mstsc, vncviewer")
                    }

                    QQC2.Label {
                        text: qsTr("Viewer window titles (any of):")
                        font.bold: true
                        font.pointSize: 10 * remoteLinkRoot.fontScale
                        height: 28
                        verticalAlignment: Text.AlignVCenter
                    }

                    QQC2.TextField {
                        id: remoteViewerTitleField
                        width: 170
                        font.family: "monospace"
                        font.pointSize: 10 * remoteLinkRoot.fontScale
                        selectByMouse: true
                        placeholderText: qsTr("e.g. Remote Desktop")
                    }

                    QQC2.Label {
                        text: qsTr("Allowed remote IDs:")
                        font.bold: true
                        font.pointSize: 10 * remoteLinkRoot.fontScale
                        height: 28
                        verticalAlignment: Text.AlignVCenter
                    }

                    QQC2.TextField {
                        id: remoteViewerIdsField
                        width: 150
                        font.family: "monospace"
                        font.pointSize: 10 * remoteLinkRoot.fontScale
                        selectByMouse: true
                        placeholderText: qsTr("e.g. work-pc, home-pc")
                    }
                }

                QQC2.Label {
                    text: qsTr("In each box, commas mean \"or\": the viewer matches if the active window's app name or title contains any listed value. Datagrams from IDs not in the list above are ignored. If several remotes are active at once, the most recently received profile wins. Source addresses are not filtered, so set the shared secret to keep other machines from spoofing an ID.")
                    font.pointSize: 10 * remoteLinkRoot.fontScale
                    color: Kirigami.Theme.disabledTextColor
                    Layout.fillWidth: true
                    wrapMode: Text.WordWrap
                }
            }

            RowLayout {
                visible: remoteLinkRoot.linkMode !== "off"
                Layout.fillWidth: true
                spacing: 6

                QQC2.Label {
                    text: qsTr("Shared secret (optional, same on both ends):")
                    font.bold: true
                    font.pointSize: 10 * remoteLinkRoot.fontScale
                }

                QQC2.TextField {
                    id: remoteSecretField
                    Layout.fillWidth: true
                    Layout.minimumWidth: 140
                    Layout.preferredWidth: 1
                    font.family: "monospace"
                    font.pointSize: 10 * remoteLinkRoot.fontScale
                    selectByMouse: true
                    echoMode: remoteLinkRoot.showRemoteSecret ? TextInput.Normal : TextInput.Password
                    placeholderText: qsTr("Signs each datagram with HMAC-SHA256")
                }

                QQC2.Button {
                    font.pointSize: 10 * remoteLinkRoot.fontScale
                    text: remoteLinkRoot.showRemoteSecret ? qsTr("Hide") : qsTr("Show")
                    implicitHeight: 28
                    onClicked: remoteLinkRoot.showRemoteSecret = !remoteLinkRoot.showRemoteSecret
                }
            }

            Flow {
                Layout.fillWidth: true
                spacing: 8

                QQC2.Button {
                    font.pointSize: 10 * remoteLinkRoot.fontScale
                    icon.name: "dialog-ok-apply"
                    text: qsTr("Apply Remote Link Settings")
                    highlighted: true
                    font.bold: true
                    onClicked: {
                        const portNum = parseInt(
                            remoteLinkRoot.linkMode === "remote"
                                ? remoteRemotePortField.text.trim()
                                : remoteLocalPortField.text.trim(),
                            10) || 52007
                        if (deviceController.applyRemoteLinkConfig(
                            remoteLinkRoot.linkMode,
                            remoteHostField.text.trim(),
                            portNum,
                            remoteListenAddressField.text.trim(),
                            remoteViewerAppField.text.trim(),
                            remoteViewerTitleField.text.trim(),
                            remoteViewerIdsField.text.trim(),
                            remoteSecretField.text.trim(),
                            remoteRemoteIdField.text.trim()
                        )) {
                            remoteLinkRoot.syncRemoteLinkFieldsFromController()
                            remoteLinkRoot.remoteFeedback = qsTr("✓ %1").arg(deviceController.remoteLinkStatus)
                        } else {
                            remoteLinkRoot.remoteFeedback = qsTr("✗ %1").arg(deviceController.statusMessage)
                        }
                    }
                }
            }

            QQC2.Label {
                visible: remoteLinkRoot.remoteFeedback.length > 0
                text: remoteLinkRoot.remoteFeedback
                font.family: "monospace"
                font.pointSize: 10 * remoteLinkRoot.fontScale
                font.bold: true
                color: remoteLinkRoot.remoteFeedback.startsWith("✓")
                    ? Kirigami.Theme.positiveTextColor
                    : Kirigami.Theme.neutralTextColor
                Layout.fillWidth: true
                wrapMode: Text.WordWrap
            }
        }
    }
}
