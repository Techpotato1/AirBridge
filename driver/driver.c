#include "driver.h"

static VOID
AirBridgeCancelPendingRead(
    _In_ PFILE_CONTEXT FileCtx
)
{
    WDFREQUEST pending = NULL;
    KIRQL oldIrql;

    KeAcquireSpinLock(&FileCtx->Lock, &oldIrql);
    pending = FileCtx->PendingRead;
    FileCtx->PendingRead = NULL;
    KeReleaseSpinLock(&FileCtx->Lock, oldIrql);

    if (pending != NULL) {
        (VOID)WdfRequestCancelSentRequest(pending);
        WdfObjectDereference(pending);
    }
}

static VOID
AirBridgeL2capIndicationCallback(
    _In_ PVOID Context,
    _In_ INDICATION_CODE Indication,
    _In_ PINDICATION_PARAMETERS Parameters
)
{
    UNREFERENCED_PARAMETER(Parameters);
    PFILE_CONTEXT fileCtx = (PFILE_CONTEXT)Context;
    if (!fileCtx) {
        return;
    }

    if (Indication == IndicationRemoteDisconnect) {
        KIRQL oldIrql;
        KeAcquireSpinLock(&fileCtx->Lock, &oldIrql);
        fileCtx->Connected = FALSE;
        KeReleaseSpinLock(&fileCtx->Lock, oldIrql);

        AirBridgeCancelPendingRead(fileCtx);
    }
}

static NTSTATUS
AirBridgeSendBrbSync(
    _In_ PDEVICE_CONTEXT DevCtx,
    _In_ PBRB Brb
)
{
    WDF_MEMORY_DESCRIPTOR memDesc;
    WDF_MEMORY_DESCRIPTOR_INIT_BUFFER(&memDesc, Brb, Brb->BrbHeader.Length);

    return WdfIoTargetSendInternalIoctlOthersSynchronously(
        DevCtx->IoTarget,
        NULL,
        IOCTL_INTERNAL_BTH_SUBMIT_BRB,
        &memDesc,
        NULL,
        NULL,
        NULL,
        NULL
    );
}

static VOID
AirBridgeTransferCompletion(
    _In_ WDFREQUEST Request,
    _In_ WDFIOTARGET Target,
    _In_ PWDF_REQUEST_COMPLETION_PARAMS Params,
    _In_ WDFCONTEXT Context
)
{
    UNREFERENCED_PARAMETER(Target);
    PDEVICE_CONTEXT devCtx = (PDEVICE_CONTEXT)Context;
    PREQ_CONTEXT reqCtx = GetReqContext(Request);
    NTSTATUS status = Params->IoStatus.Status;
    ULONG_PTR bytesTransferred = 0;

    if (reqCtx && reqCtx->IsRead) {
        WDFFILEOBJECT fileObj = WdfRequestGetFileObject(Request);
        PFILE_CONTEXT fileCtx = fileObj ? GetFileContext(fileObj) : NULL;
        if (fileCtx) {
            BOOLEAN shouldDeref = FALSE;
            KIRQL oldIrql;

            KeAcquireSpinLock(&fileCtx->Lock, &oldIrql);
            if (fileCtx->PendingRead == Request) {
                fileCtx->PendingRead = NULL;
                shouldDeref = TRUE;
            }
            KeReleaseSpinLock(&fileCtx->Lock, oldIrql);

            if (shouldDeref) {
                WdfObjectDereference(Request);
            }
        }
        reqCtx->IsRead = FALSE;
    }

    if (reqCtx && reqCtx->Brb) {
        if (NT_SUCCESS(status)) {
            bytesTransferred = reqCtx->Brb->BrbL2caAclTransfer.BufferSize;
        }
        if (devCtx && devCtx->ProfileDrvInterface.BthFreeBrb) {
            devCtx->ProfileDrvInterface.BthFreeBrb(reqCtx->Brb);
        }
        reqCtx->Brb = NULL;
    }

    WdfRequestCompleteWithInformation(Request, status, bytesTransferred);
}

NTSTATUS
DriverEntry(
    _In_ PDRIVER_OBJECT DriverObject,
    _In_ PUNICODE_STRING RegistryPath
)
{
    WDF_DRIVER_CONFIG config;
    WDF_DRIVER_CONFIG_INIT(&config, AirBridgeEvtDeviceAdd);
    return WdfDriverCreate(DriverObject, RegistryPath, WDF_NO_OBJECT_ATTRIBUTES, &config, WDF_NO_HANDLE);
}

NTSTATUS
AirBridgeEvtDeviceAdd(
    _In_ WDFDRIVER Driver,
    _Inout_ PWDFDEVICE_INIT DeviceInit
)
{
    UNREFERENCED_PARAMETER(Driver);
    NTSTATUS status;
    WDFDEVICE device;
    WDF_OBJECT_ATTRIBUTES devAttrs;
    WDF_OBJECT_ATTRIBUTES fileAttrs;
    WDF_OBJECT_ATTRIBUTES reqAttrs;
    WDF_FILEOBJECT_CONFIG fileConfig;
    WDF_PNPPOWER_EVENT_CALLBACKS pnpCallbacks;
    WDF_IO_QUEUE_CONFIG queueConfig;

    WDF_PNPPOWER_EVENT_CALLBACKS_INIT(&pnpCallbacks);
    pnpCallbacks.EvtDeviceSelfManagedIoInit = AirBridgeEvtSelfManagedIoInit;
    pnpCallbacks.EvtDeviceSelfManagedIoCleanup = AirBridgeEvtSelfManagedIoCleanup;
    WdfDeviceInitSetPnpPowerEventCallbacks(DeviceInit, &pnpCallbacks);

    WDF_FILEOBJECT_CONFIG_INIT(
        &fileConfig,
        AirBridgeEvtFileCreate,
        AirBridgeEvtFileClose,
        AirBridgeEvtFileCleanup
    );
    WDF_OBJECT_ATTRIBUTES_INIT_CONTEXT_TYPE(&fileAttrs, FILE_CONTEXT);
    WdfDeviceInitSetFileObjectConfig(DeviceInit, &fileConfig, &fileAttrs);

    WDF_OBJECT_ATTRIBUTES_INIT_CONTEXT_TYPE(&reqAttrs, REQ_CONTEXT);
    WdfDeviceInitSetRequestAttributes(DeviceInit, &reqAttrs);

    WdfDeviceInitSetIoType(DeviceInit, WdfDeviceIoDirect);

    WDF_OBJECT_ATTRIBUTES_INIT_CONTEXT_TYPE(&devAttrs, DEVICE_CONTEXT);
    status = WdfDeviceCreate(&DeviceInit, &devAttrs, &device);
    if (!NT_SUCCESS(status)) {
        return status;
    }

    PDEVICE_CONTEXT devCtx = GetDeviceContext(device);
    devCtx->Device = device;
    devCtx->IoTarget = WdfDeviceGetIoTarget(device);
    devCtx->HasBthAddr = FALSE;

    WDF_IO_QUEUE_CONFIG_INIT_DEFAULT_QUEUE(&queueConfig, WdfIoQueueDispatchParallel);
    queueConfig.EvtIoRead = AirBridgeEvtIoRead;
    queueConfig.EvtIoWrite = AirBridgeEvtIoWrite;

    status = WdfIoQueueCreate(device, &queueConfig, WDF_NO_OBJECT_ATTRIBUTES, NULL);
    if (!NT_SUCCESS(status)) {
        return status;
    }

    return WdfDeviceCreateDeviceInterface(device, &GUID_DEVINTERFACE_AIRBRIDGE_L2CAP, NULL);
}

NTSTATUS
AirBridgeEvtSelfManagedIoInit(
    _In_ WDFDEVICE Device
)
{
    PDEVICE_CONTEXT devCtx = GetDeviceContext(Device);
    NTSTATUS status;

    RtlZeroMemory(&devCtx->ProfileDrvInterface, sizeof(devCtx->ProfileDrvInterface));
    devCtx->HasBthAddr = FALSE;

    status = WdfFdoQueryForInterface(
        Device,
        &GUID_BTHDDI_PROFILE_DRIVER_INTERFACE,
        (PINTERFACE)&devCtx->ProfileDrvInterface,
        sizeof(BTH_PROFILE_DRIVER_INTERFACE),
        BTHDDI_PROFILE_DRIVER_INTERFACE_VERSION_FOR_QI,
        NULL
    );
    if (!NT_SUCCESS(status)) {
        RtlZeroMemory(&devCtx->ProfileDrvInterface, sizeof(devCtx->ProfileDrvInterface));
        return status;
    }

    BTH_DEVICE_INFO devInfo;
    RtlZeroMemory(&devInfo, sizeof(devInfo));
    WDF_MEMORY_DESCRIPTOR outDesc;
    WDF_MEMORY_DESCRIPTOR_INIT_BUFFER(&outDesc, &devInfo, sizeof(devInfo));

    status = WdfIoTargetSendInternalIoctlSynchronously(
        devCtx->IoTarget,
        NULL,
        IOCTL_INTERNAL_BTHENUM_GET_DEVINFO,
        NULL,
        &outDesc,
        NULL,
        NULL
    );
    if (NT_SUCCESS(status)) {
        devCtx->RemoteBthAddr = devInfo.address;
        devCtx->HasBthAddr = TRUE;
    }

    return status;
}

VOID
AirBridgeEvtSelfManagedIoCleanup(
    _In_ WDFDEVICE Device
)
{
    PDEVICE_CONTEXT devCtx = GetDeviceContext(Device);

    devCtx->HasBthAddr = FALSE;

    if (devCtx->ProfileDrvInterface.Interface.InterfaceDereference != NULL) {
        devCtx->ProfileDrvInterface.Interface.InterfaceDereference(
            devCtx->ProfileDrvInterface.Interface.Context
        );
        RtlZeroMemory(&devCtx->ProfileDrvInterface, sizeof(devCtx->ProfileDrvInterface));
    }
}

VOID
AirBridgeEvtFileCreate(
    _In_ WDFDEVICE Device,
    _In_ WDFREQUEST Request,
    _In_ WDFFILEOBJECT FileObject
)
{
    PDEVICE_CONTEXT devCtx = GetDeviceContext(Device);
    PFILE_CONTEXT fileCtx = GetFileContext(FileObject);

    RtlZeroMemory(fileCtx, sizeof(FILE_CONTEXT));
    fileCtx->DevCtx = devCtx;
    fileCtx->PendingRead = NULL;
    KeInitializeSpinLock(&fileCtx->Lock);

    if (!devCtx->HasBthAddr ||
        !devCtx->ProfileDrvInterface.BthAllocateBrb ||
        !devCtx->ProfileDrvInterface.BthFreeBrb) {
        WdfRequestComplete(Request, STATUS_DEVICE_NOT_READY);
        return;
    }

    PBRB brb = devCtx->ProfileDrvInterface.BthAllocateBrb(BRB_L2CA_OPEN_CHANNEL, AIRBRIDGE_POOL_TAG);
    if (!brb) {
        WdfRequestComplete(Request, STATUS_INSUFFICIENT_RESOURCES);
        return;
    }

    brb->BrbL2caOpenChannel.BtAddress = devCtx->RemoteBthAddr;
    brb->BrbL2caOpenChannel.Psm = AIRBRIDGE_AAP_PSM;
    brb->BrbL2caOpenChannel.ChannelFlags = CF_ROLE_EITHER | CF_LINK_ENCRYPTED;

    brb->BrbL2caOpenChannel.ConfigOut.Flags = CFG_MTU;
    brb->BrbL2caOpenChannel.ConfigOut.Mtu.Min = AIRBRIDGE_MIN_MTU;
    brb->BrbL2caOpenChannel.ConfigOut.Mtu.Max = AIRBRIDGE_PREF_MTU;
    brb->BrbL2caOpenChannel.ConfigOut.Mtu.Preferred = AIRBRIDGE_PREF_MTU;

    brb->BrbL2caOpenChannel.ConfigIn.Flags = CFG_MTU;
    brb->BrbL2caOpenChannel.ConfigIn.Mtu.Min = AIRBRIDGE_MIN_MTU;
    brb->BrbL2caOpenChannel.ConfigIn.Mtu.Max = AIRBRIDGE_MAX_IN_MTU;
    brb->BrbL2caOpenChannel.ConfigIn.Mtu.Preferred = AIRBRIDGE_PREF_MTU;

    brb->BrbL2caOpenChannel.IncomingQueueDepth = 16;
    brb->BrbL2caOpenChannel.CallbackFlags = CALLBACK_DISCONNECT;
    brb->BrbL2caOpenChannel.Callback = AirBridgeL2capIndicationCallback;
    brb->BrbL2caOpenChannel.CallbackContext = fileCtx;
    brb->BrbL2caOpenChannel.ReferenceObject = WdfDeviceWdmGetDeviceObject(Device);

    NTSTATUS status = AirBridgeSendBrbSync(devCtx, brb);
    if (NT_SUCCESS(status)) {
        KIRQL oldIrql;
        KeAcquireSpinLock(&fileCtx->Lock, &oldIrql);
        fileCtx->ChannelHandle = brb->BrbL2caOpenChannel.ChannelHandle;
        fileCtx->Connected = TRUE;
        KeReleaseSpinLock(&fileCtx->Lock, oldIrql);
    }

    devCtx->ProfileDrvInterface.BthFreeBrb(brb);
    WdfRequestComplete(Request, status);
}

VOID
AirBridgeEvtFileCleanup(
    _In_ WDFFILEOBJECT FileObject
)
{
    PFILE_CONTEXT fileCtx = GetFileContext(FileObject);
    if (!fileCtx) {
        return;
    }

    KIRQL oldIrql;
    KeAcquireSpinLock(&fileCtx->Lock, &oldIrql);
    fileCtx->Connected = FALSE;
    KeReleaseSpinLock(&fileCtx->Lock, oldIrql);

    AirBridgeCancelPendingRead(fileCtx);
}

VOID
AirBridgeEvtFileClose(
    _In_ WDFFILEOBJECT FileObject
)
{
    PFILE_CONTEXT fileCtx = GetFileContext(FileObject);
    if (!fileCtx || !fileCtx->DevCtx) {
        return;
    }

    L2CAP_CHANNEL_HANDLE channelHandle = NULL;
    KIRQL oldIrql;
    KeAcquireSpinLock(&fileCtx->Lock, &oldIrql);
    channelHandle = fileCtx->ChannelHandle;
    fileCtx->ChannelHandle = NULL;
    fileCtx->Connected = FALSE;
    KeReleaseSpinLock(&fileCtx->Lock, oldIrql);

    if (!channelHandle) {
        return;
    }

    PDEVICE_CONTEXT devCtx = fileCtx->DevCtx;
    if (!devCtx->ProfileDrvInterface.BthAllocateBrb || !devCtx->ProfileDrvInterface.BthFreeBrb) {
        return;
    }

    PBRB brb = devCtx->ProfileDrvInterface.BthAllocateBrb(BRB_L2CA_CLOSE_CHANNEL, AIRBRIDGE_POOL_TAG);
    if (brb) {
        brb->BrbL2caCloseChannel.BtAddress = devCtx->RemoteBthAddr;
        brb->BrbL2caCloseChannel.ChannelHandle = channelHandle;
        (VOID)AirBridgeSendBrbSync(devCtx, brb);
        devCtx->ProfileDrvInterface.BthFreeBrb(brb);
    }
}

static VOID
AirBridgeSubmitAclTransfer(
    _In_ WDFQUEUE Queue,
    _In_ WDFREQUEST Request,
    _In_ size_t Length,
    _In_ BOOLEAN IsRead
)
{
    WDFDEVICE device = WdfIoQueueGetDevice(Queue);
    PDEVICE_CONTEXT devCtx = GetDeviceContext(device);
    WDFFILEOBJECT fileObj = WdfRequestGetFileObject(Request);
    PFILE_CONTEXT fileCtx = fileObj ? GetFileContext(fileObj) : NULL;
    PREQ_CONTEXT reqCtx = GetReqContext(Request);

    if (!fileCtx) {
        WdfRequestComplete(Request, STATUS_DEVICE_NOT_CONNECTED);
        return;
    }

    BOOLEAN connected = FALSE;
    L2CAP_CHANNEL_HANDLE channelHandle = NULL;
    KIRQL oldIrql;
    KeAcquireSpinLock(&fileCtx->Lock, &oldIrql);
    connected = fileCtx->Connected;
    channelHandle = fileCtx->ChannelHandle;
    KeReleaseSpinLock(&fileCtx->Lock, oldIrql);

    if (!connected || !channelHandle) {
        WdfRequestComplete(Request, STATUS_DEVICE_NOT_CONNECTED);
        return;
    }

    if (!devCtx->ProfileDrvInterface.BthAllocateBrb || !devCtx->ProfileDrvInterface.BthFreeBrb) {
        WdfRequestComplete(Request, STATUS_DEVICE_NOT_READY);
        return;
    }

    PMDL mdl = NULL;
    NTSTATUS status = IsRead
        ? WdfRequestRetrieveOutputWdmMdl(Request, &mdl)
        : WdfRequestRetrieveInputWdmMdl(Request, &mdl);

    if (!NT_SUCCESS(status) || !mdl) {
        WdfRequestComplete(Request, status);
        return;
    }

    PBRB brb = devCtx->ProfileDrvInterface.BthAllocateBrb(BRB_L2CA_ACL_TRANSFER, AIRBRIDGE_POOL_TAG);
    if (!brb) {
        WdfRequestComplete(Request, STATUS_INSUFFICIENT_RESOURCES);
        return;
    }

    brb->BrbL2caAclTransfer.BtAddress = devCtx->RemoteBthAddr;
    brb->BrbL2caAclTransfer.ChannelHandle = channelHandle;
    brb->BrbL2caAclTransfer.TransferFlags = IsRead
        ? (ACL_TRANSFER_DIRECTION_IN | ACL_SHORT_TRANSFER_OK)
        : ACL_TRANSFER_DIRECTION_OUT;
    brb->BrbL2caAclTransfer.BufferSize = (ULONG)Length;
    brb->BrbL2caAclTransfer.BufferMDL = mdl;
    brb->BrbL2caAclTransfer.Buffer = NULL;

    reqCtx->Brb = brb;
    reqCtx->IsRead = IsRead;

    WDF_OBJECT_ATTRIBUTES memAttrs;
    WDF_OBJECT_ATTRIBUTES_INIT(&memAttrs);
    memAttrs.ParentObject = Request;
    WDFMEMORY brbMem = NULL;

    status = WdfMemoryCreatePreallocated(&memAttrs, brb, brb->BrbHeader.Length, &brbMem);
    if (!NT_SUCCESS(status)) {
        devCtx->ProfileDrvInterface.BthFreeBrb(brb);
        reqCtx->Brb = NULL;
        reqCtx->IsRead = FALSE;
        WdfRequestComplete(Request, status);
        return;
    }

    status = WdfIoTargetFormatRequestForInternalIoctlOthers(
        devCtx->IoTarget,
        Request,
        IOCTL_INTERNAL_BTH_SUBMIT_BRB,
        brbMem,
        NULL,
        NULL,
        NULL,
        NULL,
        NULL
    );
    if (!NT_SUCCESS(status)) {
        devCtx->ProfileDrvInterface.BthFreeBrb(brb);
        reqCtx->Brb = NULL;
        reqCtx->IsRead = FALSE;
        WdfRequestComplete(Request, status);
        return;
    }

    WdfRequestSetCompletionRoutine(Request, AirBridgeTransferCompletion, devCtx);

    if (IsRead) {
        WDFREQUEST oldPending = NULL;
        BOOLEAN stillConnected = FALSE;

        WdfObjectReference(Request);

        KeAcquireSpinLock(&fileCtx->Lock, &oldIrql);
        stillConnected = (fileCtx->Connected && fileCtx->ChannelHandle != NULL) ? TRUE : FALSE;
        if (stillConnected) {
            oldPending = fileCtx->PendingRead;
            fileCtx->PendingRead = Request;
        }
        KeReleaseSpinLock(&fileCtx->Lock, oldIrql);

        if (oldPending != NULL) {
            WdfObjectDereference(oldPending);
        }

        if (!stillConnected) {
            WdfObjectDereference(Request);
            devCtx->ProfileDrvInterface.BthFreeBrb(brb);
            reqCtx->Brb = NULL;
            reqCtx->IsRead = FALSE;
            WdfRequestComplete(Request, STATUS_DEVICE_NOT_CONNECTED);
            return;
        }
    }

    if (!WdfRequestSend(Request, devCtx->IoTarget, WDF_NO_SEND_OPTIONS)) {
        status = WdfRequestGetStatus(Request);

        if (IsRead) {
            BOOLEAN shouldDeref = FALSE;
            KeAcquireSpinLock(&fileCtx->Lock, &oldIrql);
            if (fileCtx->PendingRead == Request) {
                fileCtx->PendingRead = NULL;
                shouldDeref = TRUE;
            }
            KeReleaseSpinLock(&fileCtx->Lock, oldIrql);

            if (shouldDeref) {
                WdfObjectDereference(Request);
            }
        }

        devCtx->ProfileDrvInterface.BthFreeBrb(brb);
        reqCtx->Brb = NULL;
        reqCtx->IsRead = FALSE;
        WdfRequestComplete(Request, status);
    }
}

VOID
AirBridgeEvtIoRead(
    _In_ WDFQUEUE Queue,
    _In_ WDFREQUEST Request,
    _In_ size_t Length
)
{
    AirBridgeSubmitAclTransfer(Queue, Request, Length, TRUE);
}

VOID
AirBridgeEvtIoWrite(
    _In_ WDFQUEUE Queue,
    _In_ WDFREQUEST Request,
    _In_ size_t Length
)
{
    AirBridgeSubmitAclTransfer(Queue, Request, Length, FALSE);
}
