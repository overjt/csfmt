using System;
using System.Threading.Tasks;

class C
{
    void M()
    {
        await using (var a = b)
        {
        }
    }
}