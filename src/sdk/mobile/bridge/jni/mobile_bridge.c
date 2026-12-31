#include "CanaveralBridge.h"
#include <jni.h>
#include <limits.h>

static JavaVM *vm;
static jclass bridge;
static jmethodID complete;

JNIEXPORT jint JNICALL JNI_OnLoad(JavaVM *java_vm, void *reserved) {
    (void)reserved;
    JNIEnv *env;
    if ((*java_vm)->GetEnv(java_vm, (void **)&env, JNI_VERSION_1_6) != JNI_OK) {
        return JNI_ERR;
    }
    jclass local = (*env)->FindClass(env, "org/canaveral/sdk/NativeBridge");
    if (local == NULL) {
        return JNI_ERR;
    }
    complete = (*env)->GetStaticMethodID(env, local, "complete", "(J[B)V");
    if (complete == NULL) {
        return JNI_ERR;
    }
    bridge = (*env)->NewGlobalRef(env, local);
    if (bridge == NULL) {
        return JNI_ERR;
    }
    vm = java_vm;
    return JNI_VERSION_1_6;
}

static void reply(uint64_t id, const uint8_t *bytes, size_t length) {
    JNIEnv *env;
    jint state = (*vm)->GetEnv(vm, (void **)&env, JNI_VERSION_1_6);
    if (state == JNI_EDETACHED) {
#ifdef __ANDROID__
        if ((*vm)->AttachCurrentThread(vm, &env, NULL) != JNI_OK) {
#else
        if ((*vm)->AttachCurrentThread(vm, (void **)&env, NULL) != JNI_OK) {
#endif
            return;
        }
    } else if (state != JNI_OK) {
        return;
    }
    jbyteArray result = length <= INT_MAX ? (*env)->NewByteArray(env, (jsize)length) : NULL;
    if (result != NULL) {
        (*env)->SetByteArrayRegion(env, result, 0, (jsize)length, (const jbyte *)bytes);
        (*env)->CallStaticVoidMethod(env, bridge, complete, (jlong)id, result);
        (*env)->DeleteLocalRef(env, result);
    } else {
        if ((*env)->ExceptionCheck(env)) {
            (*env)->ExceptionClear(env);
        }
        (*env)->CallStaticVoidMethod(env, bridge, complete, (jlong)id, NULL);
    }
    if (state == JNI_EDETACHED) {
        (*vm)->DetachCurrentThread(vm);
    }
}

JNIEXPORT jlong JNICALL Java_org_canaveral_sdk_NativeBridge_nextID(JNIEnv *env, jclass type) {
    (void)env;
    (void)type;
    return (jlong)cvl_mobile_id();
}

JNIEXPORT jboolean JNICALL Java_org_canaveral_sdk_NativeBridge_start(JNIEnv *env, jclass type, jlong id, jbyteArray input) {
    (void)type;
    jsize length = (*env)->GetArrayLength(env, input);
    jbyte *bytes = (*env)->GetByteArrayElements(env, input, NULL);
    if (bytes == NULL) {
        return JNI_FALSE;
    }
    int started = cvl_mobile_start((uint64_t)id, (const uint8_t *)bytes, (size_t)length, reply);
    (*env)->ReleaseByteArrayElements(env, input, bytes, JNI_ABORT);
    return started ? JNI_TRUE : JNI_FALSE;
}

JNIEXPORT void JNICALL Java_org_canaveral_sdk_NativeBridge_cancel(JNIEnv *env, jclass type, jlong id) {
    (void)env;
    (void)type;
    cvl_mobile_cancel((uint64_t)id);
}

JNIEXPORT void JNICALL Java_org_canaveral_sdk_NativeBridge_release(JNIEnv *env, jclass type, jlong id) {
    (void)env;
    (void)type;
    cvl_mobile_release((uint64_t)id);
}
