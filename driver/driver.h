#pragma once

#include <ntddk.h>
#include <wdf.h>
#include <initguid.h>
#include <bthdef.h>
#include <bthsdpdef.h>
#include <bthddi.h>
#include <bthioctl.h>
#include <bthguid.h>

// Device interface GUID for user-mode Rust client (AirBridge)
// {7A8E4B21-9D3C-4F12-A5B6-8C9E01234567}
DEFINE_GUID(GUID_DEVINTERFACE_AIRBRIDGE_L2CAP,
    0x7a8e4b21, 0x9d3c, 0x4f12, 0xa5, 0xb6, 0x8c, 0x9e, 0x01, 0x23, 0x45, 0x67);

#define AIRBRIDGE_AAP_PSM       0x1001
#define AIRBRIDGE_MIN_MTU       48
#define AIRBRIDGE_PREF_MTU      2582
#define AIRBRIDGE_MAX_IN_MTU    65535
#define AIRBRIDGE_POOL_TAG      'rBiA'

typedef struct _DEVICE_CONTEXT {
    WDFDEVICE Device;
    WDFIOTARGET IoTarget;
    BTH_PROFILE_DRIVER_INTERFACE ProfileDrvInterface;
    BTH_ADDR RemoteBthAddr;
    BOOLEAN HasBthAddr;
} DEVICE_CONTEXT, *PDEVICE_CONTEXT;

WDF_DECLARE_CONTEXT_TYPE_WITH_NAME(DEVICE_CONTEXT, GetDeviceContext)

typedef struct _FILE_CONTEXT {
    PDEVICE_CONTEXT DevCtx;
    L2CAP_CHANNEL_HANDLE ChannelHandle;
    BOOLEAN Connected;
    WDFREQUEST PendingRead;
    KSPIN_LOCK Lock;
} FILE_CONTEXT, *PFILE_CONTEXT;

WDF_DECLARE_CONTEXT_TYPE_WITH_NAME(FILE_CONTEXT, GetFileContext)

typedef struct _REQ_CONTEXT {
    PBRB Brb;
    BOOLEAN IsRead;
} REQ_CONTEXT, *PREQ_CONTEXT;

WDF_DECLARE_CONTEXT_TYPE_WITH_NAME(REQ_CONTEXT, GetReqContext)

DRIVER_INITIALIZE DriverEntry;
EVT_WDF_DRIVER_DEVICE_ADD AirBridgeEvtDeviceAdd;
EVT_WDF_DEVICE_SELF_MANAGED_IO_INIT AirBridgeEvtSelfManagedIoInit;
EVT_WDF_DEVICE_SELF_MANAGED_IO_CLEANUP AirBridgeEvtSelfManagedIoCleanup;
EVT_WDF_DEVICE_FILE_CREATE AirBridgeEvtFileCreate;
EVT_WDF_FILE_CLEANUP AirBridgeEvtFileCleanup;
EVT_WDF_FILE_CLOSE AirBridgeEvtFileClose;
EVT_WDF_IO_QUEUE_IO_READ AirBridgeEvtIoRead;
EVT_WDF_IO_QUEUE_IO_WRITE AirBridgeEvtIoWrite;
