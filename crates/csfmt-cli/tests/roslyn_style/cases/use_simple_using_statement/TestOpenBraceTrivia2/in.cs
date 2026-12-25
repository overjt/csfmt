using System.Security.Cryptography;

class C
{
    public static byte[] ComputeMD5Hash(byte[] source)
    {
#pragma warning disable CA5351 // Do Not Use Broken Cryptographic Algorithms
        using (var md5 = MD5.Create())
#pragma warning restore CA5351 // Do Not Use Broken Cryptographic Algorithms
        { // comment
            return md5.ComputeHash(source);
        }
    }
}