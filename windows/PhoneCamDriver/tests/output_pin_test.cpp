#include <windows.h>
#include <dshow.h>
#include <dvdmedia.h>

#include "guids.h"

#include <cstdio>
#include <cstdlib>
#include <limits>

#define CHECK(condition) do { if (!(condition)) { \
    std::fprintf(stderr, "Failed at line %d: %s\n", __LINE__, #condition); \
    std::exit(1); \
} } while (false)

static void FreeType(AM_MEDIA_TYPE* type) {
    CoTaskMemFree(type->pbFormat);
    if (type->pUnk) type->pUnk->Release();
    CoTaskMemFree(type);
}

int main() {
    CHECK(SUCCEEDED(CoInitializeEx(nullptr, COINIT_MULTITHREADED)));
    HMODULE dll = LoadLibraryW(L"PhoneCamDriver.dll");
    CHECK(dll);
    auto factoryFor = reinterpret_cast<decltype(&DllGetClassObject)>(GetProcAddress(dll, "DllGetClassObject"));
    auto canUnload = reinterpret_cast<decltype(&DllCanUnloadNow)>(GetProcAddress(dll, "DllCanUnloadNow"));
    CHECK(factoryFor && canUnload);
    IClassFactory* factory = nullptr;
    CHECK(factoryFor(CLSID_PhoneCamFilter, IID_PPV_ARGS(&factory)) == S_OK);
    IBaseFilter* filter = nullptr;
    CHECK(factory->CreateInstance(nullptr, IID_PPV_ARGS(&filter)) == S_OK);
    factory->Release();
    IPin* pin = nullptr;
    CHECK(filter->FindPin(L"Output", &pin) == S_OK);
    filter->Release();
    CHECK(canUnload() == S_FALSE);

    IAMStreamConfig* config = nullptr;
    CHECK(pin->QueryInterface(IID_PPV_ARGS(&config)) == S_OK);
    int count = 0, size = 0;
    CHECK(config->GetNumberOfCapabilities(&count, &size) == S_OK);
    CHECK(count == 15 && size == sizeof(VIDEO_STREAM_CONFIG_CAPS));
    VIDEO_STREAM_CONFIG_CAPS caps{};
    AM_MEDIA_TYPE* type = nullptr;
    CHECK(config->GetStreamCaps(count - 1, &type, reinterpret_cast<BYTE*>(&caps)) == S_OK);
    CHECK(config->SetFormat(type) == S_OK);
    auto* header = reinterpret_cast<VIDEOINFOHEADER2*>(type->pbFormat);
    header->bmiHeader.biHeight = std::numeric_limits<LONG>::min();
    CHECK(config->SetFormat(type) == VFW_E_INVALIDMEDIATYPE);
    FreeType(type);

    IEnumMediaTypes* types = nullptr;
    CHECK(pin->EnumMediaTypes(&types) == S_OK);
    CHECK(types->Next(1, &type, nullptr) == S_OK);
    header = reinterpret_cast<VIDEOINFOHEADER2*>(type->pbFormat);
    CHECK(header->bmiHeader.biWidth == 3840 && header->bmiHeader.biHeight == 2160);
    CHECK(header->AvgTimePerFrame == 166667 && type->lSampleSize == 12441600);
    FreeType(type);
    CHECK(types->Next(1, &type, nullptr) == S_FALSE);
    types->Release();
    config->Release();
    pin->Release();
    CHECK(canUnload() == S_OK);
    FreeLibrary(dll);
    CoUninitialize();
}
