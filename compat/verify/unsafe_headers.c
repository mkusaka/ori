/* U16. Reviewed C counterparts to the Rust declarations pinned in unsafe_review.tsv.
 * Use the header's opaque pointer names here; Rust erases those to c_void.
 * This compares prototypes, not just whether an implicit conversion is possible. */
#define _GNU_SOURCE
#include <arpa/inet.h>
#include <stddef.h>
#include <stdint.h>
#include <unistd.h>
#include <iconv.h>
#include <curl/curl.h>
#include <expat.h>
#include <openssl/ssl.h>
#include <openssl/err.h>
#include <openssl/hmac.h>
#include <openssl/x509v3.h>
#define TYPE(x,t) _Static_assert(__builtin_types_compatible_p(__typeof__(x),t), #x)
#define FN(name,ret,...) TYPE(&name,ret (*)(__VA_ARGS__))
#define SIZE(t,n) _Static_assert(sizeof(t)==(n), #t)
#define OFFSET(t,f,n) _Static_assert(offsetof(t,f)==(n), #t "." #f)
SIZE(int,4); SIZE(long,8); SIZE(void *,8); SIZE(size_t,8); SIZE(socklen_t,4);
SIZE(iconv_t,8); SIZE(void (*)(void),8);
FN(inet_ntop,const char *,int,const void *,char *,socklen_t);
FN(iconv_open,iconv_t,const char *,const char *);
FN(iconv,size_t,iconv_t,char **,size_t *,char **,size_t *);
FN(iconv_close,int,iconv_t);
#ifdef __APPLE__
#include <mach-o/dyld.h>
#include <crt_externs.h>
/* Darwin's public API gives the address of the process environment. */
TYPE(*_NSGetEnviron(),char **);
#include <CoreServices/CoreServices.h>
#include <dispatch/dispatch.h>
FN(_NSGetExecutablePath,int,char *,uint32_t *);
FN(CFStringCreateWithCString,CFStringRef,CFAllocatorRef,const char *,CFStringEncoding);
FN(CFArrayCreate,CFArrayRef,CFAllocatorRef,const void **,CFIndex,const CFArrayCallBacks *);
FN(CFRelease,void,CFTypeRef);
SIZE(CFIndex,8); SIZE(CFStringEncoding,4); SIZE(Boolean,1);
SIZE(FSEventStreamContext,40);
OFFSET(FSEventStreamContext,version,0); OFFSET(FSEventStreamContext,info,8);
OFFSET(FSEventStreamContext,retain,16); OFFSET(FSEventStreamContext,release,24);
OFFSET(FSEventStreamContext,copyDescription,32);
TYPE(((FSEventStreamContext *)0)->release,void (*)(const void *));
TYPE((FSEventStreamCallback)0,void (*)(ConstFSEventStreamRef,void *,size_t,void *,const uint32_t *,const uint64_t *));
FN(FSEventStreamCreate,FSEventStreamRef,CFAllocatorRef,FSEventStreamCallback,FSEventStreamContext *,CFArrayRef,uint64_t,double,uint32_t);
FN(FSEventStreamSetDispatchQueue,void,FSEventStreamRef,dispatch_queue_t);
FN(FSEventStreamStart,Boolean,FSEventStreamRef);
FN(FSEventStreamStop,void,FSEventStreamRef);
FN(FSEventStreamInvalidate,void,FSEventStreamRef);
FN(FSEventStreamRelease,void,FSEventStreamRef);
FN(dispatch_queue_create,dispatch_queue_t,const char *,dispatch_queue_attr_t);
FN(dispatch_sync_f,void,dispatch_queue_t,void *,void (*)(void *));
FN(dispatch_release,void,dispatch_object_t);
SIZE(dispatch_object_t,8);
#else
TYPE(environ,char **);
#endif
SIZE(CURLsslset,4); SIZE(curl_sslbackend,4); SIZE(CURLUcode,4); SIZE(CURLUPart,4);
SIZE(CURLoption,4); SIZE(CURLINFO,4); SIZE(curl_off_t,8);
SIZE(curl_ssl_backend,16); OFFSET(curl_ssl_backend,id,0); OFFSET(curl_ssl_backend,name,8);
FN(curl_global_sslset,CURLsslset,curl_sslbackend,const char *,const curl_ssl_backend ***);
FN(curl_url,CURLU *,void);
FN(curl_url_set,CURLUcode,CURLU *,CURLUPart,const char *,unsigned);
/* Some releases qualify the input URL with const. Both accept a mutable handle. */
_Static_assert(__builtin_types_compatible_p(__typeof__(&curl_url_get),CURLUcode (*)(const CURLU *,CURLUPart,char **,unsigned)) ||
               __builtin_types_compatible_p(__typeof__(&curl_url_get),CURLUcode (*)(CURLU *,CURLUPart,char **,unsigned)), "curl_url_get");
FN(curl_url_cleanup,void,CURLU *);
TYPE((curl_write_callback)0,size_t (*)(char *,size_t,size_t,void *));
TYPE((curl_read_callback)0,size_t (*)(char *,size_t,size_t,void *));
TYPE((curl_seek_callback)0,int (*)(void *,curl_off_t,int));
TYPE((curl_debug_callback)0,int (*)(CURL *,curl_infotype,char *,size_t,void *));
SIZE(curl_infotype,4); SIZE(CURLcode,4);
#if LIBCURL_VERSION_NUM >= 0x075300
SIZE(struct curl_header,48); OFFSET(struct curl_header,name,0); OFFSET(struct curl_header,value,8);
OFFSET(struct curl_header,amount,16); OFFSET(struct curl_header,index,24);
OFFSET(struct curl_header,origin,32); OFFSET(struct curl_header,anchor,40);
FN(curl_easy_header,CURLHcode,CURL *,const char *,size_t,unsigned,int,struct curl_header **);
#endif
#if LIBCURL_VERSION_NUM >= 0x080300
FN(curl_global_trace,CURLcode,const char *);
#endif
SIZE(enum XML_Status,4); SIZE(enum XML_Error,4); SIZE(XML_Char,1);
FN(XML_ParserCreate,XML_Parser,const char *);
FN(XML_ParserFree,void,XML_Parser);
FN(XML_SetUserData,void,XML_Parser,void *);
FN(XML_SetElementHandler,void,XML_Parser,void (*)(void *,const char *,const char **),void (*)(void *,const char *));
FN(XML_SetCharacterDataHandler,void,XML_Parser,void (*)(void *,const char *,int));
FN(XML_Parse,enum XML_Status,XML_Parser,const char *,int,int);
FN(XML_GetErrorCode,enum XML_Error,XML_Parser);
FN(XML_ErrorString,const char *,enum XML_Error);
FN(TLS_method,const SSL_METHOD *,void);
FN(SSL_CTX_new,SSL_CTX *,const SSL_METHOD *);
FN(SSL_CTX_set_options,uint64_t,SSL_CTX *,uint64_t);
FN(SSL_CTX_set_verify,void,SSL_CTX *,int,SSL_verify_cb);
FN(SSL_CTX_set_default_verify_paths,int,SSL_CTX *);
FN(SSL_new,SSL *,SSL_CTX *);
FN(SSL_set_rfd,int,SSL *,int); FN(SSL_set_wfd,int,SSL *,int);
FN(SSL_ctrl,long,SSL *,int,long,void *);
FN(SSL_connect,int,SSL *); FN(SSL_get_error,int,const SSL *,int);
FN(SSL_get1_peer_certificate,X509 *,const SSL *);
FN(SSL_get_verify_result,long,const SSL *);
FN(SSL_read,int,SSL *,void *,int); FN(SSL_write,int,SSL *,const void *,int);
FN(SSL_shutdown,int,SSL *); FN(SSL_free,void,SSL *);
FN(ERR_get_error,unsigned long,void); FN(ERR_error_string_n,void,unsigned long,char *,size_t);
FN(X509_get_ext_d2i,void *,const X509 *,int,int *,int *);
FN(X509_get_subject_name,X509_NAME *,const X509 *);
FN(X509_NAME_get_index_by_NID,int,const X509_NAME *,int,int);
FN(X509_NAME_get_entry,X509_NAME_ENTRY *,const X509_NAME *,int);
FN(X509_NAME_ENTRY_get_data,ASN1_STRING *,const X509_NAME_ENTRY *);
FN(X509_free,void,X509 *);
FN(OPENSSL_sk_num,int,const OPENSSL_STACK *);
FN(OPENSSL_sk_value,void *,const OPENSSL_STACK *,int);
FN(GENERAL_NAME_get0_value,void *,const GENERAL_NAME *,int *);
FN(GENERAL_NAMES_free,void,GENERAL_NAMES *);
FN(ASN1_STRING_get0_data,const unsigned char *,const ASN1_STRING *);
FN(ASN1_STRING_length,int,const ASN1_STRING *);
FN(EVP_EncodeBlock,int,unsigned char *,const unsigned char *,int);
FN(EVP_DecodeBlock,int,unsigned char *,const unsigned char *,int);
FN(EVP_md5,const EVP_MD *,void);
FN(HMAC,unsigned char *,const EVP_MD *,const void *,int,const unsigned char *,size_t,unsigned char *,unsigned *);
