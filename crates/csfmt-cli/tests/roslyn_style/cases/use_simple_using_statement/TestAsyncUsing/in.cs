using System;
using System.Threading.Tasks;

class C
{
    void M()
    {
        async using (var a = b)
        {
        }
    }
}